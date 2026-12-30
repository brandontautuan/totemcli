"""Black-box framing, lifecycle, cancellation and approval tests."""
import json
import select
import subprocess
import unittest

from sandbox import NATIVE


class Peer:
    def __init__(self, owner, cli, protocol, *args):
        self.test = owner
        self.id = 0
        self.proc = subprocess.Popen(
            [cli, protocol, *args], env=owner.env, cwd=owner.root,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            bufsize=0,
        )
        owner.addCleanup(self.close)
        self.events = []

    def close(self):
        self.proc.stdin.close()
        try:
            self.proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()
        self.proc.stdout.close()
        self.proc.stderr.close()

    def write(self, message):
        self.proc.stdin.write(json.dumps(message).encode() + b"\n")

    def notify(self, method, **params):
        self.write(dict(jsonrpc="2.0", method=method, params=params))

    def read(self):
        self.test.assertTrue(select.select([self.proc.stdout], [], [], 9)[0], "Timed out")
        line = self.proc.stdout.readline()
        if not line:
            self.test.fail(self.proc.stderr.read(1000).decode(errors="replace"))
        msg = json.loads(line)
        self.test.assertEqual(msg["jsonrpc"], "2.0")
        return msg

    def request(self, method, **params):
        self.id += 1
        self.write(dict(jsonrpc="2.0", id=self.id, method=method, params=params))

    def call(self, method, **params):
        self.request(method, **params)
        while True:
            answer = self.read()
            if "id" in answer:
                self.test.assertEqual(answer["id"], self.id)
                return answer
            self.events.append(answer)

    def tool(self, name, **args):
        return self.call("tools/call", name=name, arguments=args)["result"]


class BridgeTests:
    def peer(self, mode, *args):
        return Peer(self, self.cli, mode, *args)

    def batch(self, *args, body="", ok=True):
        p = subprocess.run([self.cli, "--json", *args], cwd=self.root, env=self.env,
                           input=body, capture_output=True, text=True, timeout=15)
        self.assertEqual(p.returncode == 0, ok, p.stderr)
        self.assertEqual(len(p.stdout.splitlines()), 1, p.stderr)
        result = json.loads(p.stdout)
        self.assertEqual(result["version"], 1)
        self.assertIs(result["ok"], ok)
        self.assertIs(result["applied"], False)
        return result

    def test_capabilities_is_offline_and_does_not_launch_installed_workers(self):
        cli = self.root / "pi"
        cli.write_text("#!/bin/sh\n: > launched\n")
        cli.chmod(0o755)
        self.env["PATH"] = str(self.root)
        self.env["TOTEMCLI_BASE_URL"] = "invalid endpoint"
        self.env["TOTEMCLI_AGENTS"] = "unavailable.json"
        self.env["TOTEMCLI_API_KEY"] = "never-print-this"
        text = self.run_cli("--capabilities")
        info = json.loads(text)
        self.assertNotIn("never-print-this", text)
        self.assertNotIn(str(self.root), text)
        self.assertEqual([r["id"] for r in info["workers"] if r["onPath"]], ["cli:pi"])
        self.assertEqual(info["edits"]["maxEdits"], 64)
        self.assertIn("resource_link", info["stdio"]["acp"]["promptTypes"])
        self.assertFalse(info["json"]["writes"])
        self.assertEqual(self.run_cli("--capabilities", "--file", "add.rs", success=False), "")
        self.assertFalse((self.root / "launched").exists())
        self.assertFalse(self.server.calls)

    def test_json_setup_errors_do_not_leak_paths_or_send_a_request(self):
        missing = "missing-file-never-print.py"
        reply = self.batch("--preview", "--file", missing, body="{}", ok=False)
        self.assertEqual(reply["operation"], "preview")
        self.assertEqual(reply["stage"], "setup")
        self.assertNotIn(missing, str(reply))
        self.assertNotIn("diff", reply)
        self.assertFalse(self.server.calls)

    def test_json_unchecked_edits_and_chat_are_machine_readable(self):
        self.env["TOTEMCLI_PERMISSIONS"] = "auto"
        self.server.answers = ["answer\nsecond line",
                               json.dumps(dict(before="left - right", after="left + right"))]
        chat = self.batch("--file", "add.rs", body="@auto -- Just explain.")
        self.assertEqual(chat["answer"], "answer\nsecond line")
        self.assertIn("@auto", str(self.server.calls[0][1]))
        self.assertNotIn("/route", str(self.server.calls))
        edit = self.batch("--file", "add.rs", "--edit", "repair")
        self.assertFalse(edit["verified"])
        self.assertIsNone(edit["baselinePassed"])
        self.assertEqual(edit["status"], "untested")
        self.assertEqual(edit["attempts"], 1)
        self.assertIn("left + right", edit["diff"])
        self.assertEqual(self.file.read_text(), self.original)

    def test_json_preview_is_model_free_and_rejects_invalid_input(self):
        self.env["TOTEMCLI_BASE_URL"] = "invalid endpoint"
        flags = ("--preview", "--file", "add.rs")
        payload = dict(edits=[dict(file=1, before="left - right", after="left + right")])
        preview = self.batch(*flags, body=json.dumps(payload))
        self.assertEqual(preview["operation"], "preview")
        self.assertEqual(preview["status"], "untested")
        self.assertIn("left + right", preview["diff"])
        for invalid in ["{}", "invalid", json.dumps(dict(edits=[
                dict(file=1, before="left - right", after="something"),
                dict(file=1, before=" - ", after=" * "),
        ]))]:
            bad = self.batch(*flags, body=invalid, ok=False)
            self.assertEqual(bad["status"], "error")
            self.assertEqual(bad["stage"], "execution")
            self.assertNotIn("diff", bad)
        self.assertEqual(self.file.read_text(), self.original)
        self.assertFalse(self.server.calls)

    def test_json_preview_accepts_git_and_own_diffs_without_touching_sources(self):
        def git(*args, data=None):
            return subprocess.run(["git", "-c", "core.autocrlf=false", *args],
                                  cwd=self.root, env=dict(self.env, GIT_CONFIG_NOSYSTEM="1",
                                  GIT_CONFIG_GLOBAL="/dev/null"), check=True, text=True,
                                  input=data, capture_output=True).stdout

        another = self.root / "more lines.txt"
        other = "\n".join(f"value {i}" for i in range(28))
        another.write_text(other)
        git("init", "-q")
        git("add", "--", self.file.name, another.name)
        self.file.write_text(self.original.replace("left - right", "left + right"))
        another.write_text(other.replace("value 0", "first").replace("value 27", "last"))
        diff = git("diff", "--no-ext-diff", "--no-color")
        self.assertEqual(diff.count("@@ -"), 3)
        self.assertIn("\\ No newline at end of file", diff)
        self.file.write_text(self.original)
        another.write_text(other)
        args = ("--file", self.file.name, "--add", another.name, "--preview")
        result = self.batch(*args, body=diff)
        self.assertEqual(result["status"], "untested")
        self.assertIn("+first\n", result["diff"])
        self.assertIn("+last\n", result["diff"])
        git("apply", "--check", "-", data=result["diff"])
        self.assertEqual(self.batch(*args, body=result["diff"]), result)
        self.assertEqual(self.file.read_text(), self.original)
        self.assertEqual(another.read_text(), other)
        self.assertFalse(self.server.calls)

    def test_json_preview_diff_fails_closed_for_misaligned_or_extra_changes(self):
        self.file.write_text("top\none\nend\n")
        diff = "--- a/add.rs\n+++ b/add.rs\n@@ -2 +2 @@ label\n-one\n+two\n"
        args = ("--file", self.file.name, "--preview")
        self.assertIn("+two\n", self.batch(*args, body=diff)["diff"])
        for bad in [diff.replace("-2 +2", "-1 +1"), diff.replace("-2 +2", "-2 +1"),
                    diff.replace("-one", "-ONE"), diff.replace("+2 @", "+2,3 @"),
                    diff.replace("a/add.rs", "a/test.rs"), diff.replace("b/add.rs", "b/test.rs"),
                    "diff --git a/else b/else\n" + diff, diff + diff, diff[:-1],
                    diff + "trailing text\n", diff + "--- a/unselected\n+++ b/unselected\n",
                    diff + "@@ -2 +2 @@\n-one\n+more\n", diff.replace("2 +2", "9999999999999999999999 +2")]:
            with self.subTest(diff=bad):
                result = self.batch(*args, body=bad, ok=False)
                self.assertEqual(result["stage"], "execution")
                self.assertNotIn("diff", result)
        self.assertFalse(self.server.calls)
        self.assertEqual(self.file.read_text(), "top\none\nend\n")

    def test_json_preview_diff_explicit_creation_only(self):
        diff = ("diff --git a/new.py b/new.py\nnew file mode 100644\n--- /dev/null\n"
                "+++ b/new.py\n@@ -0,0 +1 @@\n+hello = 42\n")
        args = ("--file", self.file.name, "--preview")
        self.batch(*args, body=diff, ok=False)
        result = self.batch(*args, "--create", "new.py", body=diff)
        self.assertIn("+hello = 42", result["diff"])
        self.assertFalse((self.root / "new.py").exists())
        self.assertFalse(self.server.calls)

    @unittest.skipUnless(NATIVE, "native verifier")
    def test_json_verification_includes_private_guard_without_exposing_it(self):
        source = self.root / "calc.py"
        source.write_text("def gap(a,b): return a - b\n")
        (self.root / "checks.py").write_text("from calc import gap\nassert gap(1,3)==2\n")
        (self.root / "guard.py").write_text("from calc import gap\nassert gap(802,2)==800\n")
        flags = ("--file", source.name, "--test", "checks.py", "--guard", "guard.py")
        check = self.batch(*flags, "--check", ok=False)
        self.assertEqual(check["status"], "failed")
        weak = self.batch(*flags, "--preview", ok=False, body=json.dumps(dict(
            edits=[dict(file=1, before="a - b", after="b - a")])))
        self.assertEqual(weak["status"], "failed")
        self.assertNotIn("diff", weak)
        diff = ("--- a/calc.py\n+++ b/calc.py\n@@ -1 +1 @@\n"
                "-def gap(a,b): return a - b\n+def gap(a,b): return b - a\n")
        self.assertEqual(self.batch(*flags, "--preview", body=diff, ok=False), weak)
        checked = self.batch(*flags, "--preview", body=diff.replace("return b - a", "return abs(a - b)"))
        self.assertTrue(checked["verified"])
        self.assertNotIn("802", json.dumps(checked))
        self.assertFalse(self.server.calls)
        self.server.answers = [json.dumps(dict(before="a - b", after="abs(a - b)"))]
        good = self.batch(*flags, "--solve", "return absolute difference")
        self.assertEqual(good["status"], "passed")
        self.assertTrue(good["verified"])
        self.assertFalse(good["baselinePassed"])
        self.assertEqual(good["attempts"], 1)
        self.assertIn("abs(a - b)", good["diff"])
        self.assertEqual(source.read_text(), "def gap(a,b): return a - b\n")
        for data in (self.server.calls, good, weak, check):
            self.assertNotIn("802", str(data))
            self.assertNotIn("guard.py", str(data))

    def test_json_refuses_mixed_or_interactive_modes(self):
        for args in [
            ("--json", "--mcp"), ("--json", "--acp"), ("--json", "--session", "s"),
            ("--json", "--solve", "--edit"), ("--json", "--preview", "--check"),
            ("--preview",), ("--json", "--preview", "--model", "personal"),
            ("--json", "--check", "prompt"), ("--json", "--team", "a,b"),
        ]:
            self.assertEqual(self.run_cli(*args, success=False), "")
        self.assertFalse(self.server.calls)

    def test_mcp_bridge_limits_scope_and_never_writes(self):
        self.env["TOTEMCLI_BASE_URL"] = "invalid endpoint"
        self.env["TOTEMCLI_AGENTS"] = "does-not-exist.json"
        peer = self.peer("--mcp", "--file", "add.rs")
        self.assertIn("error", peer.call("tools/list"))
        peer.proc.stdin.write(b"bad json\n")
        self.assertEqual(peer.read()["error"]["code"], -32700)
        init = peer.call("initialize", protocolVersion="2025-06-18")
        self.assertEqual(init["result"]["protocolVersion"], "2025-06-18")
        self.assertIn("error", peer.call("tools/list"))
        peer.notify("notifications/initialized")
        names = [t["name"] for t in peer.call("tools/list")["result"]["tools"]]
        self.assertEqual(names, ["totem_context", "totem_preview"])
        self.assertIn("error", peer.call("tools/call", name="totem_apply", arguments={}))
        envelope = peer.tool("totem_context")
        ctx = json.loads(envelope["content"][0]["text"])
        self.assertEqual(envelope["structuredContent"], ctx)
        self.assertEqual(ctx["files"][0]["text"], self.original)
        self.assertTrue(peer.tool("totem_context", path="unselected.txt")["isError"])
        change = dict(file=1, before="left - right", after="left + right")
        self.assertTrue(peer.tool("totem_preview", edits=[dict(change, file=2)])["isError"])
        self.assertTrue(peer.tool("totem_preview", edits=[dict(change, path="other")])["isError"])
        proposed = json.loads(peer.tool("totem_preview", edits=[change])["content"][0]["text"])
        self.assertEqual(proposed["status"], "untested")
        self.assertFalse(proposed["verified"])
        self.assertIn("left + right", proposed["diff"])
        self.assertEqual(self.file.read_text(), self.original)
        self.file.write_text("newer local edits\n")
        self.assertTrue(peer.tool("totem_preview", edits=[change])["isError"])
        self.assertTrue(peer.tool("totem_context")["isError"])
        self.assertFalse(self.server.calls)

    def test_mcp_bridge_keeps_legacy_clients_text_only(self):
        peer = self.peer("--mcp", "--file", "add.rs")
        init = peer.call("initialize", protocolVersion="2025-03-26")
        self.assertEqual(init["result"]["protocolVersion"], "2025-03-26")
        peer.notify("notifications/initialized")
        envelope = peer.tool("totem_context")
        self.assertNotIn("structuredContent", envelope)
        self.assertEqual(json.loads(envelope["content"][0]["text"])["files"][0]["text"],
                         self.original)

    @unittest.skipUnless(NATIVE, "native verifier")
    def test_mcp_bridge_private_checks_and_stale_inputs(self):
        (self.root / "calc.py").write_text("def gap(x,y): return x - y\n")
        (self.root / "check.py").write_text("from calc import gap\nassert gap(1,3)==2\n")
        guard = self.root / "holdout.py"
        guard.write_text("from calc import gap\nassert gap(913,1)==912\n")
        peer = self.peer("--mcp", "--file", "calc.py", "--test", "check.py", "--guard", guard.name)
        peer.call("initialize", protocolVersion="2025-11-25")
        peer.notify("notifications/initialized")
        baseline = peer.tool("totem_check")
        self.assertTrue(baseline["isError"])
        weak = dict(file=1, before="x - y", after="y - x")
        rejected = peer.tool("totem_preview", edits=[weak])
        self.assertTrue(rejected["isError"])
        self.assertIn("Private check failed", str(rejected))
        good = peer.tool("totem_preview", edits=[dict(weak, after="abs(x - y)")])
        self.assertTrue(json.loads(good["content"][0]["text"])["verified"])
        context = peer.tool("totem_context")
        guard.write_text("newer\n")
        stale = peer.tool("totem_check")
        self.assertTrue(stale["isError"])
        for item in (baseline, rejected, good, context, stale):
            self.assertNotIn(guard.name, str(item))
            self.assertNotIn("913", str(item))
        self.assertFalse(self.server.calls)

    def test_acp_bridge_references_only_selected_files_and_public_checks(self):
        (self.root / "public.py").write_text("assert True\n")
        hidden = self.root / "guard.py"
        hidden.write_text("assert 831 == 831\n")
        peer = self.peer("--acp", "--model", "personal", "--file", self.file.name,
                         "--test", "public.py", "--guard", hidden.name)
        peer.call("initialize", protocolVersion=1)
        sid = peer.call("session/new", cwd=str(self.root), mcpServers=[])["result"]["sessionId"]
        def link(uri):
            return dict(type="resource_link", name="untrusted-link-label", uri=uri)
        def send(*parts):
            return peer.call("session/prompt", sessionId=sid, prompt=list(parts))
        for uri in [hidden.as_uri(), (self.root / "other.txt").as_uri(),
                    "https://example.invalid/file?content=831", "file://another-host/add.rs"]:
            bad = send(link(uri))
            self.assertEqual(bad["error"]["code"], -32602)
            self.assertNotIn(uri, str(bad))
        self.assertFalse(self.server.calls)
        self.server.answers = ["selected", "just a link"]
        public = link((self.root / "public.py").as_uri() + "#L1")
        file = link(self.file.as_uri() + "?private-parameter")
        reply = send(public, dict(type="text", text="Compare these"), file, public)
        self.assertEqual(reply["result"]["stopReason"], "end_turn")
        task = json.loads(self.server.calls[0][1]["messages"][-1]["content"])["task"]
        self.assertIn("Compare these", task)
        self.assertIn('["public.py","add.rs"]', task)
        self.assertEqual(send(file)["result"]["stopReason"], "end_turn")
        for value in ["private-parameter", "untrusted-link-label", "file://", "guard.py", "831"]:
            self.assertNotIn(value, str(self.server.calls))

    def test_acp_bridge_sessions_and_cancellation(self):
        peer = self.peer("--acp", "--model", "personal", "--file", self.file.name)
        self.assertIn("error", peer.call("session/new", cwd=str(self.root), mcpServers=[]))
        self.assertEqual(peer.call("initialize", protocolVersion=1)["result"]["protocolVersion"], 1)
        self.assertIn("error", peer.call("session/new", cwd="/", mcpServers=[]))
        self.assertIn("error", peer.call("session/new", cwd=str(self.root), mcpServers=[{}]))
        def new():
            return peer.call("session/new", cwd=str(self.root), mcpServers=[])["result"]["sessionId"]
        a, b = new(), new()
        self.assertNotEqual(a, b)
        def message(sid, text):
            return dict(sessionId=sid, prompt=[dict(type="text", text=text)])
        self.assertIn("error", peer.call("session/prompt", sessionId=a, prompt=[dict(type="image")]))
        self.server.answers = ["scoped reply", "second reply", "fresh reply"]
        for sid, task in [(a,"private topic"), (a,"continue"), (b,"new topic")]:
            reply = peer.call("session/prompt", **message(sid, task))
            self.assertEqual(reply["result"]["stopReason"], "end_turn")
            self.assertEqual(peer.events[-1]["params"]["sessionId"], sid)
            self.assertEqual(peer.events[-1]["params"]["update"]["sessionUpdate"], "agent_message_chunk")
        self.assertIn("scoped reply", str(self.server.calls[1]))
        self.assertNotIn("scoped reply", str(self.server.calls[2]))
        del self.server.answers
        self.server.hold_edit = True
        self.server.cancelled = True
        peer.request("session/prompt", **message(a,"cancel me"))
        self.assertTrue(self.server.waiting.wait(4))
        peer.notify("session/cancel", sessionId=a)
        self.assertEqual(peer.read()["result"]["stopReason"], "cancelled")
        self.assertEqual(peer.call("session/close", sessionId=a)["result"], {})
        self.assertIn("error", peer.call("session/prompt", **message(a, "closed")))
        self.assertEqual(peer.call("ping")["result"], {})
        self.server.release.set()

    def test_acp_bridge_close_cancels_work_and_queued_prompts(self):
        peer = self.peer("--acp", "--model", "personal")
        peer.call("initialize", protocolVersion=1)
        ids = [peer.call("session/new", cwd=str(self.root), mcpServers=[])["result"]["sessionId"]
               for _ in range(2)]
        def submit(sid):
            peer.request("session/prompt", sessionId=sid, prompt=[dict(type="text", text="wait")])
            return peer.id
        self.server.hold_edit = True
        self.server.cancelled = True
        one = submit(ids[0])
        self.assertTrue(self.server.waiting.wait(5))
        two = submit(ids[1])
        peer.notify("session/cancel", sessionId=ids[1])
        self.assertEqual(peer.read(), dict(jsonrpc="2.0", id=two, result=dict(stopReason="cancelled")))
        self.assertIn("error", peer.call("session/prompt", sessionId=ids[0],
                                         prompt=[dict(type="text", text="overlap")]))
        peer.request("session/close", sessionId=ids[0])
        self.assertEqual(peer.read(), dict(jsonrpc="2.0", id=one, result=dict(stopReason="cancelled")))
        self.assertEqual(peer.read(), dict(jsonrpc="2.0", id=peer.id, result={}))
        self.assertEqual(peer.call("session/close", sessionId=ids[0])["result"], {})
        self.assertEqual(len(self.server.calls), 1)
        self.server.release.set()

    @unittest.skipUnless(NATIVE, "native verifier")
    def test_acp_bridge_solve_returns_diff_without_writing(self):
        path = self.root / "calc.py"
        original = "def add(x,y): return x - y\n"
        path.write_text(original)
        (self.root / "checks.py").write_text("from calc import add\nassert add(2,3)==5\n")
        peer = self.peer("--acp", "--file", path.name, "--test", "checks.py")
        peer.call("initialize", protocolVersion=1)
        sid = peer.call("session/new", cwd=str(self.root), mcpServers=[])["result"]["sessionId"]
        self.server.answers = [json.dumps(dict(before="x - y", after="x + y"))]
        reply = peer.call("session/prompt", sessionId=sid, prompt=[
            dict(type="resource_link", uri=path.as_uri(), name="calc.py"),
            dict(type="text", text="/solve add")])
        self.assertEqual(reply["result"]["stopReason"], "end_turn")
        change = peer.events[-1]["params"]["update"]["content"]["text"]
        self.assertIn("checks passed", change)
        self.assertIn("+++ b/calc.py", change)
        self.assertEqual(path.read_text(), original)
        self.assertEqual(len(self.server.calls), 1)

    def test_bridge_incompatible_modes(self):
        for args in [
            ("--mcp",), ("--acp", "--mcp"), ("--acp", "--check"),
            ("--mcp", "--file", "add.rs", "--edit", "fix"),
            ("--mcp", "--file", "add.rs", "--session", "new"),
            ("--acp", "--agent", "auto"), ("--acp", "--route", "test"),
        ]:
            self.assertEqual(self.run_cli(*args, success=False), "")
        self.assertFalse(self.server.calls)
