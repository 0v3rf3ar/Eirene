"""Regression tests for the historical comparison using disposable, synthetic data."""

import json
from pathlib import Path
import sqlite3
import tempfile
import unittest

import harness_traces


class TraceTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)

    def test_eirene_partial_and_complete(self):
        def result(call_id, name, content):
            return dict(t="tool_result", name=name, tool_call_id=call_id, content=content)

        meter = dict(input_tokens=100, cached_input_tokens=80, output_tokens=10,
                     request_count=2, compaction_count=1, reasoning_tokens=6)
        rows = [
            dict(t="user", content="secret prompt"),
            dict(t="assistant", tool_calls=[
                dict(id="a", arguments=dict(path="secret.src")),
                dict(id="b", arguments=dict(path="secret.src", offset=1, limit=1)),
            ]),
            result("a", "read_file", "first\nsecret line\n"),
            result("b", "read_file", "2: secret line\n"),
            dict(t="turn_status", status="completed", **meter),
            dict(t="compact", usage=dict(meter, request_count=1, compaction_count=0)),
            result("orphan", "secret-tool-name", "secret tool output"),
        ]
        session = self.root / "abcd.jsonl"
        session.write_text("".join(json.dumps(row) + "\n" for row in rows))
        report, _ = harness_traces.eirene("abcd", self.root).analyze("secret.src", True)
        self.assertNotIn("secret", json.dumps(report))
        self.assertEqual(report["pre_edit_matching_lines"], 1)
        self.assertEqual(report["unmatched_results"], 1)
        self.assertEqual(report["compactions"], 2)
        self.assertEqual(report["request_count"], 3)
        self.assertEqual(report["tokens"]["uncached_input"], 40)
        self.assertEqual(report["tokens"]["reasoning"], 12)
        self.assertIsNone(report["tokens"]["recorded_cost_usd"])
        with session.open("a") as out:
            out.write(json.dumps(dict(t="turn_status", status="cancelled", input_tokens=0,
                                      input_reported=False, cache_reported=False)) + "\n")
        incomplete = harness_traces.eirene("abcd", self.root).summary
        self.assertIsNone(incomplete["request_count"])
        self.assertIsNone(incomplete["tokens"]["input"])
        self.assertIsNone(incomplete["tokens"]["cache_hit_percent"])

    def test_opencode_uses_v2_order_and_separate_step_totals(self):
        path = self.root / "test database.db"
        db = sqlite3.connect(path)
        try:
            db.executescript("""
                CREATE TABLE session_v2(id, version, time_created, time_idle, tokens_input,
                  tokens_cache_read, tokens_cache_write, tokens_output, tokens_reasoning, cost);
                CREATE TABLE session_message(session_id, seq, type, id, data);
                CREATE TABLE session_part(session_id, message_id, ordinal, type, data);
                INSERT INTO session_v2 VALUES ('sess', '2.4.6', 1000, 1700, 35, 60, 10, 7, 2, 0.02);
            """)
            step = dict(tokens=dict(input=30, cache=dict(read=60, write=10), output=6, reasoning=2),
                        cost=0.01, time=dict(created=1200, completed=1500), finish="tool-calls")
            db.execute("INSERT INTO session_message VALUES ('sess', 1, 'assistant', 'm1', ?)",
                       (json.dumps(step),))
            for ordinal, name in [(2, "secret-tool"), (1, "shell")]:
                state = dict(status="completed", metadata=dict(exit=1 if ordinal == 1 else 0),
                             input=dict(command="secret command"),
                             content=[dict(type="text", text="secret output")])
                data = dict(state=state, name=name, time=dict(created=1300, completed=1500))
                db.execute("INSERT INTO session_part VALUES ('sess', 'm1', ?, 'tool', ?)",
                           (ordinal, json.dumps(data)))
            db.commit()
        finally:
            db.close()
        before = path.read_bytes()
        report, _ = harness_traces.opencode("sess", path).analyze(None, True)
        self.assertEqual(before, path.read_bytes())
        self.assertNotIn("secret", json.dumps(report))
        self.assertEqual(report["events"][0]["tool"], "shell")
        self.assertEqual(report["tools_per_step"], {2: 1})
        self.assertEqual(report["nonzero_exits"], 1)
        self.assertEqual(report["reported_tool_failures"], 0)
        self.assertEqual(report["tokens"]["input"], 105)
        self.assertEqual(report["step_tokens"]["input"], 100)
        self.assertEqual(report["step_tokens"]["uncached_input"], 40)
        self.assertEqual(report["step_tokens"]["output"], 6)
        self.assertEqual(report["step_tokens"]["reasoning"], 2)


if __name__ == "__main__":
    unittest.main()
