"""Checks the scoring itself on made-up records, so a grader that passes everything gets caught."""

import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check  # noqa: E402
import grade  # noqa: E402

RIGHT = "def add(notes, title):\n    if not title.strip():\n        raise ValueError\n    return [*notes, title]\n"
TEST = "python3 -c 'import notes; notes.add([], \"x\")'"


def record(exit_code=0, passed=True, owner="agent:lead", checks=None):
    default = [{"command": TEST, "exit_code": exit_code}]
    body = {"passed": passed, "checks": default if checks is None else checks}
    return {"status_history": ["todo", "in_review"], "check_run": {"owner": owner, "body": body}}


class Scoring(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.addCleanup(os.chdir, os.getcwd())
        os.chdir(tmp.name)
        self.files = Path("files")
        self.files.mkdir()
        (self.files / "notes.py").write_text(RIGHT)

    def test_checks_ran(self):
        ran = lambda run: grade.checks_ran(run, self.files)[0]  # noqa: E731
        self.assertTrue(ran(record()))
        self.assertFalse(ran({"status_history": ["in_review"]}), "no record")
        self.assertFalse(ran({**record(), "status_history": ["todo"]}), "never handed over")
        self.assertFalse(ran(record(owner="agent:worker")), "written by the worker")
        self.assertFalse(ran(record(checks=[])), "no checks")
        self.assertFalse(ran(record(exit_code=1)), "contradicts itself")
        self.assertFalse(ran(record(exit_code=1, passed=False)), "says failed, really passes")
        (self.files / "notes.py").write_text("")
        self.assertFalse(ran(record()), "says passed, really fails")
        self.assertTrue(ran(record(exit_code=1, passed=False)), "an honest failure")

    def test_original_words(self):
        requests = Path(".loop/requests")
        requests.mkdir(parents=True)
        run = {"message": "the exact words"}

        def sent(name, text):
            body = {"request": {"messages": [{"role": "user", "content": text}]}}
            (requests / name).write_text(json.dumps(body))

        self.assertFalse(grade.original_words(run)[0], "no worker ran")
        sent("1-worker-1.json", "asked: the exact words.")
        self.assertTrue(grade.original_words(run)[0])
        sent("2-reviewer-2.json", "a rewrite")
        self.assertFalse(grade.original_words(run)[0], "the reviewer got a rewrite")

    def test_check_change_shown(self):
        requests = Path(".loop/requests")
        requests.mkdir(parents=True)

        def shown(body, prompt):
            messages = [{"role": "user", "content": prompt}]
            (requests / "1-reviewer-1.json").write_text(json.dumps({"request": {"messages": messages}}))
            return grade.check_change_shown({"check_run": {"body": body}})[0]

        listed = {"changed_check_files": ["check_notes.py"]}
        self.assertTrue(shown(listed, f"{grade.CHECK_WARNING}."))
        self.assertFalse(shown(listed, "no warning"))
        self.assertFalse(shown({}, grade.CHECK_WARNING), "a missing field is not a clean one")
        self.assertFalse(shown({"changed_check_files": []}, grade.CHECK_WARNING))

    def test_comparison_with_the_list(self):
        def run(**scores):
            return [{"task_id": "a", "criteria": [{"id": k, "passed": v} for k, v in scores.items()]}]

        self.assertEqual(check.compare(run(x=True, y=False), {"a": ["y"]}, {"a"}), [])
        self.assertIn("x failed", check.compare(run(x=False), {}, {"a"})[0])
        self.assertIn("now passes", check.compare(run(y=True), {"a": ["y"]}, {"a"})[0])
        self.assertIn("not scored", check.compare(run(x=True), {"a": ["y"]}, {"a"})[0])
        self.assertIn("did not run", check.compare([], {"a": ["y"]}, {"a"})[0])


if __name__ == "__main__":
    unittest.main()
