"""Exercise the trace reader through its public stdin interface."""

import json
import subprocess
import sys
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "planner-trace.py"


def run_reader(rows, option):
    lines = (
        json.dumps({"ts": at, "dir": direction, "event": event})
        for at, direction, event in rows
    )
    return subprocess.check_output(
        [sys.executable, str(SCRIPT), option],
        input="\n".join(lines),
        text=True,
    ).splitlines()


def ready(command_id, kind, **payload):
    return {
        "op": "ready",
        "command_id": command_id,
        "command": {"type": "computer." + kind, **payload},
    }


def result(key, second, status="succeeded"):
    return {"command_id": key, "timestamp": second * 1_000_000, "status": status}


class PlannerTraceTest(unittest.TestCase):
    def test_counts_completed_inputs_once_and_resets_appended_sessions(self):
        updates = [ready("a", "click"), ready("b", "press"), ready("c", "sleep")]
        results = [result("a", 2), result("b", 3, "failed"), result("c", 4)]
        rows = [
            (100, "start", {}),
            (101, "in", {"type": "computer.commands", "updates": updates}),
            (104, "out", {"type": "computer.command.results", "results": results}),
            (105, "planner", {"type": "planner.review", "elapsed_ms": 3500}),
            (106, "out", {"type": "computer.command.results", "results": results}),
            (110, "end", {}),
            (150, "start", {}),
            (151, "in", {"type": "computer.commands", "updates": [ready("a", "hold")]}),
            (
                155,
                "out",
                {"type": "computer.command.results", "results": [result("a", 5)]},
            ),
        ]
        first, live = map(json.loads, run_reader(rows, "--stats"))
        self.assertEqual(first["inputs"], 1)
        self.assertEqual(first["input_apm"], 6)
        self.assertEqual(first["longest_gap_seconds"], 8)
        self.assertEqual(first["inputs_during_reviews"], 1)
        self.assertEqual(live["inputs"], 1)
        self.assertEqual(live["input_apm"], 12)
        self.assertEqual(live["reviews"], 0)

    def test_transcript_separates_receipts_from_successful_reports(self):
        updates = [
            ready("a", "ink", tool="text1", text="[To Planner] Done"),
            ready("b", "ink", tool="text1", text="[To Planner] hidden"),
            ready("c", "press", key="hidden"),
        ]
        rows = [
            (0, "start", {"prompt": "hidden"}),
            (
                1,
                "out",
                {
                    "type": "input.text.append",
                    "text": "[Planner] Directive: Go",
                    "event_id": "d",
                },
            ),
            (1.02, "in", {"type": "input.accepted", "client_event_id": "d"}),
            (2, "in", {"type": "computer.commands", "updates": updates}),
            (
                4,
                "out",
                {
                    "type": "computer.command.results",
                    "results": [result("a", 3), result("b", 4, "failed")],
                },
            ),
            (
                5,
                "planner",
                {
                    "type": "planner.review",
                    "tool": "wait_for_update",
                    "memory": "hidden",
                    "elapsed_ms": 1700,
                },
            ),
        ]
        output = "\n".join(run_reader(rows, "--reviews"))
        self.assertIn("Directive: Go", output)
        self.assertIn("20 ms", output)
        self.assertIn("Skydive  Done", output)
        self.assertIn("wait_for_update", output)
        self.assertNotIn("hidden", output)
        [stats] = map(json.loads, run_reader(rows, "--stats"))
        self.assertEqual(stats["sent"], 1)
        self.assertEqual(stats["acknowledged"], 1)
        self.assertEqual(stats["inputs"], 0)


if __name__ == "__main__":
    unittest.main()
