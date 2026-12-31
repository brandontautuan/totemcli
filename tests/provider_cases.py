"""Check each HTTP wire format with a disposable local endpoint."""
import json
import os
import subprocess
import sys
import unittest


def events(*rows):
    return "".join("event: " + row["type"] + "\r\ndata: " + json.dumps(row, ensure_ascii=False)
                   + "\r\n\r\n" for row in rows), "text/event-stream"


def completed(text):
    return {"status": "completed", "output": [
        {"type": "reasoning", "summary": [{"text": "internal"}]},
        {"type": "message", "role": "assistant",
         "content": [{"type": "output_text", "text": text}]},
    ]}


class ProviderTests:
    def test_multiline_standalone_prompt_preserves_actual_newlines(self):
        task = 'Return Python code.\ndef f():\n    return "a\\nb"'
        self.run_cli(task)
        self.assertEqual(self.server.calls[-1][1]["messages"][-1]["content"], task)
        self.run_cli("--file", "add.rs", task)
        scoped = json.loads(self.server.calls[-1][1]["messages"][-1]["content"])
        self.assertEqual(scoped["task"], task)
        self.assertEqual(scoped["file"]["content"], self.original)

    def test_multiline_backup_preserves_the_literal_task(self):
        self.server.limits = {"primary": (429, "rate_limit_error")}
        for task in ['Write a test.\nUse UTF-8.', '{\n"task":"part of a file", "extra":"not metadata"\n}']:
            self.server.calls.clear()
            self.run_cli("--model", "primary", "--backup", "reserve", task)
            first, second = [request for _, request in self.server.calls]
            self.assertEqual(first["messages"][-1]["content"], task)
            self.assertEqual(second["model"], "reserve")
            context = json.loads(second["messages"][-1]["content"])
            self.assertEqual(context["task"], task)
            self.assertNotIn("extra", context)

    def test_pi_workers_are_explicit_ephemeral_and_text_only(self):
        tools = self.root.parent / "client-bin"
        tools.mkdir()
        self.env.update(PATH=str(tools) + os.pathsep + self.env["PATH"],
                        TOTEMCLI_ROUTER_URL=self.env.pop("TOTEMCODE_ROUTER_URL"),
                        TOTEMCLI_BASE_URL=self.env.pop("TOTEMCODE_BASE_URL"),
                        TOTEMCLI_API_KEY="test-only", ANTHROPIC_API_KEY="test-only",
                        OPENAI_API_KEY="test-only", TOTEMCLI_ROUTER_KEY="test-only")
        for name in ("pi", "pi-bolt"):
            path = tools / name
            path.write_text(
                "#!/usr/bin/env python3\n"
                "import json,os,sys\n"
                "assert not any(k.startswith(('TOTEMCLI_', 'TOTEMCODE_', 'ANTHROPIC_', 'OPENAI_'))"
                " for k in os.environ)\n"
                "assert not os.path.exists('add.rs') and 'fixture prompt' in sys.stdin.read()\n"
                "print(json.dumps(sys.argv[1:]))\n"
            )
            path.chmod(0o700)
            args = json.loads(self.run_cli("--model", f"cli:{name}:local/model", "fixture prompt"))
            self.assertEqual(args[args.index("--model") + 1], "local/model")
            for flag in ("--no-tools", "--no-extensions", "--no-session", "--no-context-files",
                         "--no-mcp", "--no-approve", "--offline", "--no-skills", "--print"):
                self.assertIn(flag, args)
            self.assertNotIn("fixture prompt", " ".join(args))
            self.run_cli("--model", f"cli:{name}:--help", "fixture prompt", success=False)
            path.write_text("#!/bin/sh\necho partial\nexit 1\n")
            self.assertEqual(self.run_cli("--model", f"cli:{name}", "prompt", success=False), "")
        self.assertEqual(self.server.calls, [])

    def test_wire_json_edit_and_protocol_specific_auth(self):
        self.env["TOTEMCLI_BASE_URL"] = self.env.pop("TOTEMCODE_BASE_URL")
        self.env["TOTEMCLI_API_KEY"] = "test-only-wire"
        edit = json.dumps(dict(before="left - right", after="left + right"))
        for wire, payload in [
            ("responses", completed(edit)),
            ("messages", {"stop_reason": "end_turn", "content": [
                {"type": "thinking", "thinking": "internal"},
                {"type": "text", "text": edit}]}),
            ("chat-completions", {"choices": [{"message": {"content": edit}}]}),
        ]:
            self.server.wire = (json.dumps(payload),)
            out = self.run_cli("--model", wire + ":local:small", "--file", "add.rs",
                               "--edit", "fix addition")
            self.assertIn("left + right", out)
            self.assertNotIn("internal", out)
            self.assertEqual(self.file.read_text(), self.original)
            path, body = self.server.calls[-1]
            self.assertEqual(path, "/v1/" + wire.replace("-", "/"))
            self.assertEqual(body["model"], "local:small")
            self.assertIs(body["stream"], False)
            if wire == "messages":
                self.assertEqual(self.server.wire_auth, (None, "test-only-wire", "2023-06-01"))
                self.assertIn("system", body)
                self.assertGreater(body["max_tokens"], 0)
                self.assertEqual(body["messages"][0]["role"], "user")
            else:
                self.assertEqual(self.server.wire_auth, ("Bearer test-only-wire", None, None))
            if wire == "responses":
                self.assertIs(body["store"], False)
                self.assertIn("fix addition", body["input"][-1]["content"])
                self.assertNotIn("messages", body)

    def test_wire_streams_ignore_reasoning_and_await_real_completion(self):
        self.server.wire = events(
            dict(type="response.reasoning_summary_text.delta", delta="internal"),
            dict(type="response.output_text.delta", delta="a "),
            dict(type="response.output_text.done", text="a "),
            dict(type="response.output_text.delta", delta="✓"),
            dict(type="response.completed", response=completed("a ✓")),
        )
        self.assertEqual(self.run_cli("--model", "responses:test", "say hi"), "a ✓\n")
        self.server.wire = events(
            dict(type="message_start", message={}),
            dict(type="content_block_delta", delta=dict(type="thinking_delta", thinking="internal")),
            dict(type="content_block_start", content_block=dict(type="text", text="b ")),
            dict(type="content_block_delta", delta=dict(type="text_delta", text="✓")),
            dict(type="message_delta", delta=dict(stop_reason="end_turn")),
            dict(type="message_stop"),
        )
        self.assertEqual(self.run_cli("--model", "messages:test", "say hi"), "b ✓\n")
        self.assertTrue(all(body["stream"] for _, body in self.server.calls))

    def test_wire_partial_or_refused_edit_is_never_exported(self):
        edit = json.dumps(dict(before="left - right", after="left + right"))
        r = dict(type="response.output_text.delta", delta=edit)
        a = dict(type="content_block_delta", delta=dict(type="text_delta", text=edit))
        for model, reply in [
            ("responses", events(r, dict(type="response.output_text.done", text=edit))),
            ("responses", events(r, dict(type="response.incomplete"))),
            ("responses", events(r, dict(type="response.failed", response={
                "error": {"message": "private-detail"}}))),
            ("responses", events(r, dict(type="response.refusal.delta", delta="private-detail"))),
            ("responses", (json.dumps(dict(completed(edit), status="incomplete")),)),
            ("messages", events(a, dict(type="message_stop"))),
            ("messages", events(a, dict(type="message_delta", delta=dict(stop_reason="max_tokens")),
                                dict(type="message_stop"))),
            ("messages", events(a, dict(type="error", error={"message": "private-detail"}))),
            ("messages", (json.dumps(dict(stop_reason="tool_use",
                                         content=[dict(type="text", text=edit)])),)),
        ]:
            self.server.wire = reply
            proc = subprocess.run(
                [self.cli, "--model", model + ":test", "--file", "add.rs", "--edit", "fix"],
                cwd=self.root, env=self.env, capture_output=True, text=True, timeout=6,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertNotIn("private-detail", proc.stderr)
            self.assertEqual(proc.stdout, "")
            self.assertEqual(self.file.read_text(), self.original)

    @unittest.skipUnless(sys.platform == "darwin", "macOS verifier")
    def test_wire_output_cutoff_discards_partial_code_and_uses_only_remaining_attempt(self):
        path = self.root / "maths.py"
        original = "def add(x,y):\n    return x-y\n"
        path.write_text(original)
        (self.root / "visible.py").write_text("from maths import add\nassert add(2,3)==5\n")
        flags = ("--solve", "--file", path.name, "--test", "visible.py", "fix addition")
        partial = "def add(x,y):\n    return x + y  # discarded-partial"
        full = "def add(x,y):\n    return x+y"
        for wire, short, complete in [
            ("chat-completions", {"choices":[{"finish_reason":"length","message":{"content":partial}}]},
             {"choices":[{"finish_reason":"stop","message":{"content":full}}]}),
            ("messages", {"stop_reason":"max_tokens","content":[{"type":"text","text":partial}]},
             {"stop_reason":"end_turn","content":[{"type":"text","text":full}]}),
            ("responses", dict(completed(partial), status="incomplete",
                               incomplete_details={"reason":"max_output_tokens"}), completed(full)),
        ]:
            self.server.calls.clear()
            self.server.wire_replies = [(json.dumps(row),) for row in (short, complete)]
            result = self.run_cli("--model", wire + ":local", *flags)
            self.assertEqual(len(self.server.calls), 2)
            self.assertIn("return x+y", result)
            self.assertIn("Output limit reached", str(self.server.calls[1]))
            self.assertNotIn("discarded-partial", str(self.server.calls) + result)
            self.assertEqual(path.read_text(), original)
        self.server.calls.clear()
        self.server.wire_replies = [(json.dumps(short),)] * 3
        self.assertEqual(self.run_cli("--model", "responses:local", *flags, success=False), "")
        self.assertEqual(len(self.server.calls), 2)
        self.server.calls.clear()
        blocked = dict(completed(partial), status="incomplete",
                       incomplete_details={"reason":"content_filter"})
        self.server.wire_replies = [(json.dumps(blocked),), (json.dumps(complete),)]
        self.assertEqual(self.run_cli("--model", "responses:local", *flags, success=False), "")
        self.assertEqual(len(self.server.calls), 1)
        self.assertEqual(path.read_text(), original)

    def test_wire_empty_model_stays_offline(self):
        for prefix in ("responses:", "messages:", "chat-completions:"):
            self.run_cli("--model", prefix, "hello", success=False)
        self.assertEqual(self.server.calls, [])

    @unittest.skipUnless(sys.platform == "darwin" and os.getenv("TC_SLOW_TESTS") == "1",
                         "macOS verifier deadlines")
    def test_visible_candidate_deadline_is_repairable_and_guard_deadline_is_private(self):
        path = self.root / "maths.py"
        original = "def add(x,y):\n    return x-y\n"
        path.write_text(original)
        (self.root / "visible.py").write_text("from maths import add\nassert add(2,3)==5\n")
        (self.root / "private.py").write_text("from maths import add\nassert add(783,2)==785\n")
        flags = ("--solve", "--file", path.name, "--test", "visible.py", "--guard", "private.py",
                 "fix addition")
        for visible in [True, False]:
            self.server.calls.clear()
            slow = ("def add(x,y):\n    import time\n    if x == " + ("2" if visible else "783")
                    + ":\n        time.sleep(45)\n    return x+y")
            self.server.answers = [slow, "def add(x,y):\n    return x+y"]
            proc = subprocess.run([self.cli, *flags], cwd=self.root, env=self.env,
                                  capture_output=True, text=True, timeout=60)
            if visible:
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertIn("return x+y", proc.stdout)
                self.assertEqual(len(self.server.calls), 2)
                retry = json.dumps(self.server.calls[1][1])
                self.assertIn("time limit", retry)
                self.assertNotIn("private.py", retry)
                self.assertNotIn("783", retry)
                self.assertNotIn("sleep(45)", retry)
            else:
                self.assertNotEqual(proc.returncode, 0)
                self.assertIn("Local guard", proc.stderr)
                self.assertEqual(proc.stdout, "")
                self.assertEqual(len(self.server.calls), 1)
            self.assertEqual(path.read_text(), original)

    def test_events_flag_emits_ndjson_and_keeps_json_untouched(self):
        import subprocess
        proc = subprocess.run([self.cli, "--events", "--model", "chat-completions:test", "say hi"],
                              cwd=self.root, env=self.env, capture_output=True, text=True, timeout=30)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        rows = [json.loads(line) for line in proc.stdout.splitlines()]
        self.assertTrue(rows, proc.stdout)
        self.assertEqual(rows[0]["event"], "start")
        self.assertEqual(rows[-1]["event"], "done")
        deltas = "".join(r.get("text", "") for r in rows if r["event"] == "delta")
        self.assertTrue(deltas.strip(), rows)
        # --json still prints exactly one JSON object on stdout.
        plain = self.run_cli("--json", "--model", "chat-completions:test", "say hi")
        self.assertIsInstance(json.loads(plain), dict)
        # --events refuses to mix with --json.
        self.run_cli("--events", "--json", "--model", "chat-completions:test", "say hi", success=False)
