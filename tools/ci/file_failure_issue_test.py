#!/usr/bin/env python3
"""Hermetic unit and contract tests for tools/ci/file_failure_issue.py."""

from __future__ import annotations

import contextlib
import http.server
import importlib.util
import io
import json
import os
import pathlib
import shutil
import sys
import tempfile
import threading
from typing import Any
import unittest
from unittest import mock
import urllib.error
import urllib.parse
import urllib.request
import zipfile

import yaml

SCRIPT_DIR = pathlib.Path(os.path.abspath(__file__)).parent
REPO_ROOT = SCRIPT_DIR.parent.parent
SHA1 = "1111111111111111111111111111111111111111"
SHA2 = "2222222222222222222222222222222222222222"
SHA3 = "3333333333333333333333333333333333333333"
REPO = "octo-org/impromptu"


def _load_module() -> Any:
  path = SCRIPT_DIR / "file_failure_issue.py"
  spec = importlib.util.spec_from_file_location(
      "_imp_file_failure_issue", str(path)
  )
  if spec is None or spec.loader is None:
    raise RuntimeError(f"failed to load {path}")
  mod = importlib.util.module_from_spec(spec)
  sys.modules[spec.name] = mod
  prev = sys.dont_write_bytecode
  sys.dont_write_bytecode = True
  try:
    spec.loader.exec_module(mod)
  finally:
    sys.dont_write_bytecode = prev
  return mod


FFI = _load_module()


def _make_run_payload(**overrides: Any) -> dict[str, Any]:
  run_id = overrides.get("id", 100)
  repo = overrides.pop("repo", REPO)
  head_repo = overrides.pop("head_repo", repo)
  run: dict[str, Any] = {
      "id": run_id,
      "name": "CI",
      "head_sha": SHA1,
      "head_branch": "main",
      "html_url": f"https://github.com/{repo}/actions/runs/{run_id}",
      "conclusion": "failure",
      "event": "push",
      "run_started_at": "2026-12-31T07:00:00Z",
      "updated_at": "2026-12-31T07:05:00Z",
      "run_attempt": 1,
      "repository": {"full_name": repo},
      "head_repository": {"full_name": head_repo},
  }
  run.update(overrides)
  return {"workflow_run": run, "repository": {"full_name": repo}}


def _make_run(**overrides: Any) -> Any:
  return FFI.parse_workflow_run(_make_run_payload(**overrides))


def _make_job(
    job_id: int = 10,
    name: str = "Architecture & OSS Audit",
    conclusion: str = "failure",
    steps: list[dict[str, Any]] | None = None,
) -> dict[str, Any]:
  if steps is None:
    steps = [
        {
            "number": 1,
            "name": "Checkout repository",
            "conclusion": "success",
            "started_at": "2026-12-31T07:00:01Z",
            "completed_at": "2026-12-31T07:00:05Z",
        },
        {
            "number": 2,
            "name": "Run strict architecture & boundary doctor",
            "conclusion": conclusion,
            "started_at": "2026-12-31T07:00:06Z",
            "completed_at": "2026-12-31T07:00:10Z",
        },
    ]
  return {
      "id": job_id,
      "name": name,
      "conclusion": conclusion,
      "html_url": f"https://github.com/{REPO}/actions/runs/100/job/{job_id}",
      "started_at": "2026-12-31T07:00:01Z",
      "completed_at": "2026-12-31T07:00:12Z",
      "steps": steps,
  }


def _zip_bytes(entries: dict[str, bytes]) -> bytes:
  buf = io.BytesIO()
  with zipfile.ZipFile(buf, "w", compression=zipfile.ZIP_DEFLATED) as zf:
    for name, content in entries.items():
      zf.writestr(name, content)
  return buf.getvalue()


def _actions_of(plan: Any, kind: str) -> list[Any]:
  return [a for a in plan.actions if a.kind == kind]


class FileFailureIssueTest(unittest.TestCase):

  def setUp(self) -> None:
    super().setUp()
    base = (
        os.environ.get("TEST_TMPDIR")
        or os.environ.get("TMPDIR")
        or tempfile.gettempdir()
    )
    os.makedirs(base, exist_ok=True)
    self.tmp = pathlib.Path(tempfile.mkdtemp(prefix="ci_issue_", dir=base))

  def tearDown(self) -> None:
    shutil.rmtree(self.tmp, ignore_errors=True)
    super().tearDown()

  def test_new_issue_creation_on_failure(self) -> None:
    run = _make_run(id=100, head_sha=SHA1)
    jobs = FFI.parse_jobs([_make_job()])
    artifacts = FFI.parse_artifacts([{
        "id": 901,
        "name": "coverage-report",
        "size_in_bytes": 2048,
        "expired": False,
        "archive_download_url": "https://api.github.com/a/901/zip",
    }])
    log = (
        "2026-12-31T07:00:07.100Z checking boundaries\n2026-12-31T07:00:08.200Z"
        " ##[error]Process completed with exit code 1.\n"
    )
    plan = FFI.plan_reconciliation(
        FFI.ReconcileInput(
            run=run,
            jobs=jobs,
            artifacts=artifacts,
            job_logs={10: log},
            open_issues=(),
            issue_comments={},
        )
    )
    self.assertIsNone(plan.skip_reason)
    labels = [a.label_name for a in _actions_of(plan, "ensure_label")]
    self.assertEqual(labels, ["ci-failure", "agent-triage"])
    self.assertEqual(plan.actions[0].kind, "ensure_label")
    creates = _actions_of(plan, "create_issue")
    self.assertEqual(len(creates), 1)
    created = creates[0]
    self.assertEqual(created.title, "[CI Failure] CI: Architecture & OSS Audit")
    self.assertEqual(created.labels, ("ci-failure", "agent-triage"))
    for needle in (
        "<!-- imp-ci-failure:v1 workflow=ci job=architecture-oss-audit -->",
        f"<!-- imp-ci-failure-sha:{SHA1} -->",
        "| Workflow | CI |",
        "`Run strict architecture & boundary doctor`",
        f"https://github.com/{REPO}/commit/{SHA1}",
        f"https://github.com/{REPO}/actions/runs/100",
        "2026-12-31T07:05:00Z",
        "| Event | `push` |",
        "##[error]Process completed with exit code 1.",
        f"https://github.com/{REPO}/actions/runs/100/artifacts/901",
        "2.0 KiB",
        f"gh run download 100 --repo {REPO}",
        f"git checkout {SHA1}",
        "./tools/verify/doctor.sh --strict",
        "## Agent Triage Checklist",
    ):
      self.assertIn(needle, created.body)
    self.assertNotIn("2026-12-31T07:00:07.100Z", created.body)
    self.assertNotIn("First Seen SHA", created.body)

  def test_repeat_failure_deduplicates_with_diff_and_preserves_labels(
      self,
  ) -> None:
    jobs = FFI.parse_jobs([_make_job()])
    first_plan = FFI.plan_reconciliation(
        FFI.ReconcileInput(
            run=_make_run(id=100, head_sha=SHA1),
            jobs=jobs,
            artifacts=(),
            job_logs={10: "2026-12-31T07:00:07Z error: old failure\n"},
            open_issues=(),
            issue_comments={},
        )
    )
    first_body = _actions_of(first_plan, "create_issue")[0].body
    existing = FFI.IssueInfo(
        number=42,
        title="[CI Failure] CI: Architecture & OSS Audit",
        body=first_body,
        html_url=f"https://github.com/{REPO}/issues/42",
        labels=("ci-failure", "bug"),
    )
    second_plan = FFI.plan_reconciliation(
        FFI.ReconcileInput(
            run=_make_run(id=101, head_sha=SHA2),
            jobs=jobs,
            artifacts=(),
            job_logs={10: "2026-12-31T07:00:07Z error: new failure\n"},
            open_issues=(existing,),
            issue_comments={42: ()},
        )
    )
    self.assertEqual(_actions_of(second_plan, "create_issue"), [])
    comments = _actions_of(second_plan, "comment_issue")
    updates = _actions_of(second_plan, "update_issue")
    self.assertEqual(len(comments), 1)
    self.assertEqual(len(updates), 1)
    self.assertEqual(comments[0].issue_number, 42)
    self.assertIn(f"<!-- imp-ci-failure-sha:{SHA2} -->", comments[0].body)
    self.assertIn("-error: old failure", comments[0].body)
    self.assertIn("+error: new failure", comments[0].body)
    self.assertIn("runs/101", comments[0].body)
    self.assertEqual(updates[0].labels, ("agent-triage", "bug", "ci-failure"))
    self.assertIn(f"<!-- imp-ci-failure-sha:{SHA2} -->", updates[0].body)
    self.assertIn(f"<!-- imp-ci-failure-first-sha:{SHA1} -->", updates[0].body)
    self.assertIn("First Seen SHA", updates[0].body)

    # Identical log tail on a third SHA reports unchanged instead of empty diff.
    updated_issue = FFI.IssueInfo(
        number=42,
        title=updates[0].title,
        body=updates[0].body,
        html_url=existing.html_url,
        labels=updates[0].labels,
    )
    third_plan = FFI.plan_reconciliation(
        FFI.ReconcileInput(
            run=_make_run(id=102, head_sha=SHA3),
            jobs=jobs,
            artifacts=(),
            job_logs={10: "2026-12-31T07:00:09Z error: new failure\n"},
            open_issues=(updated_issue,),
            issue_comments={42: (FFI.IssueComment(1, comments[0].body),)},
        )
    )
    self.assertIn(
        "Log tail is unchanged",
        _actions_of(third_plan, "comment_issue")[0].body,
    )

  def test_same_sha_idempotency_and_crash_recovery(self) -> None:
    jobs = FFI.parse_jobs([_make_job()])
    first_body = _actions_of(
        FFI.plan_reconciliation(
            FFI.ReconcileInput(
                run=_make_run(id=100, head_sha=SHA1),
                jobs=jobs,
                artifacts=(),
                job_logs={10: "error: boom\n"},
                open_issues=(),
                issue_comments={},
            )
        ),
        "create_issue",
    )[0].body
    existing = FFI.IssueInfo(
        number=7,
        title="t",
        body=first_body,
        html_url="",
        labels=("ci-failure", "agent-triage"),
    )

    # Same-SHA re-run produces zero actions.
    rerun = FFI.plan_reconciliation(
        FFI.ReconcileInput(
            run=_make_run(id=105, head_sha=SHA1, run_attempt=2),
            jobs=jobs,
            artifacts=(),
            job_logs={10: "error: boom\n"},
            open_issues=(existing,),
            issue_comments={7: ()},
        )
    )
    self.assertEqual(rerun.actions, ())
    self.assertTrue(any("already recorded" in n for n in rerun.notes))

    # Crash after commenting SHA2 but before updating body: update only.
    dup = FFI.IssueInfo(
        number=99,
        title="dup",
        body=first_body,
        html_url="",
        labels=("ci-failure",),
    )
    partial = FFI.plan_reconciliation(
        FFI.ReconcileInput(
            run=_make_run(id=101, head_sha=SHA2),
            jobs=jobs,
            artifacts=(),
            job_logs={10: "error: boom2\n"},
            open_issues=(dup, existing),
            issue_comments={
                7: (FFI.IssueComment(1, f"<!-- imp-ci-failure-sha:{SHA2} -->"),)
            },
        )
    )
    self.assertEqual(_actions_of(partial, "comment_issue"), [])
    self.assertEqual(_actions_of(partial, "create_issue"), [])
    updates = _actions_of(partial, "update_issue")
    self.assertEqual([u.issue_number for u in updates], [7])

    # Older SHA1 re-run arriving after SHA2 body update produces zero actions.
    after_sha2 = FFI.IssueInfo(
        number=7,
        title="t",
        body=updates[0].body,
        html_url="",
        labels=updates[0].labels,
    )
    stale = FFI.plan_reconciliation(
        FFI.ReconcileInput(
            run=_make_run(id=100, head_sha=SHA1, run_attempt=3),
            jobs=jobs,
            artifacts=(),
            job_logs={10: "error: boom\n"},
            open_issues=(after_sha2,),
            issue_comments={7: ()},
        )
    )
    self.assertEqual(stale.actions, ())

  def test_multi_job_grouping_slug_collision_and_fallback(self) -> None:
    jobs = FFI.parse_jobs([
        _make_job(1, "Architecture & OSS Audit", "failure"),
        _make_job(2, "Rust Clippy, Build & Test", "timed_out"),
        _make_job(3, "Frontend TypeScript Strict Check", "success"),
        _make_job(4, "Push Relay Clippy & Test", "cancelled"),
    ])
    plan = FFI.plan_reconciliation(
        FFI.ReconcileInput(
            run=_make_run(),
            jobs=jobs,
            artifacts=(),
            job_logs={1: "audit fail", 2: "rust timeout"},
            open_issues=(),
            issue_comments={},
        )
    )
    self.assertEqual(len(_actions_of(plan, "ensure_label")), 2)
    creates = _actions_of(plan, "create_issue")
    self.assertEqual(len(creates), 2)
    self.assertIn("`Rust Clippy, Build & Test`", creates[0].body)
    self.assertIn("`Architecture & OSS Audit`", creates[1].body)
    self.assertIn("(timed_out)", creates[1].body)

    # Colliding slugs merge into one issue.
    colliding = FFI.parse_jobs([
        _make_job(11, "Check/A", "failure"),
        _make_job(12, "Check-A", "failure"),
    ])
    col_plan = FFI.plan_reconciliation(
        FFI.ReconcileInput(
            run=_make_run(),
            jobs=colliding,
            artifacts=(),
            job_logs={11: "log-one", 12: "log-two"},
            open_issues=(),
            issue_comments={},
        )
    )
    col_creates = _actions_of(col_plan, "create_issue")
    self.assertEqual(len(col_creates), 1)
    self.assertIn("log-one", col_creates[0].body)
    self.assertIn("log-two", col_creates[0].body)

    # Zero failed jobs synthesizes a workflow-level issue with job summary.
    fb_plan = FFI.plan_reconciliation(
        FFI.ReconcileInput(
            run=_make_run(),
            jobs=FFI.parse_jobs([
                _make_job(21, "Detect Changes", "success"),
                _make_job(22, "Runner Job", "cancelled", steps=[]),
            ]),
            artifacts=(),
            job_logs={},
            open_issues=(),
            issue_comments={},
        )
    )
    fb_creates = _actions_of(fb_plan, "create_issue")
    self.assertEqual(len(fb_creates), 1)
    self.assertIn(
        "<!-- imp-ci-failure:v1 workflow=ci job=workflow -->",
        fb_creates[0].body,
    )
    self.assertIn("- Runner Job: cancelled (0 steps)", fb_creates[0].body)

  def test_secret_ansi_redaction_and_marker_and_fence_safety(self) -> None:
    ghp = "ghp_" + "a1B2c3D4e5" * 4
    pat = "github_pat_" + "Z9y8X7w6V5" * 4
    gkey = "AIza" + "Sy" + "A" * 33
    aws = "AKIA" + "0123456789ABCDEF"
    slack = "xoxb-" + "1234567890" + "-abcdef12345"
    oai = "sk-proj-" + "k" * 32
    jwt = "eyJ" + "a" * 12 + ".eyJ" + "b" * 12 + "." + "c" * 12
    bearer = "tok_" + "q" * 32
    pem_begin = "-" * 5 + "BEGIN RSA " + "PRIVATE KEY" + "-" * 5
    pem_end = "-" * 5 + "END RSA " + "PRIVATE KEY" + "-" * 5
    runtime_tok = "custom-runtime-secret-98765"
    raw = "\r\n".join([
        (
            "\ufeff\x1b[31;1merror:\x1b[0m"
            " \x1b]8;;https://example.com\x07link\x1b]8;;\x07\x00"
        ),
        f"tokens: {ghp} {pat} {gkey} {aws} {slack} {oai} {jwt}",
        f"Authorization: Bearer {bearer}",
        "AUTHORIZATION: basic dXNlcjpwYXNz",
        "https://alice:s3cr3tpass@example.com/repo?sig=deadbeef123&ok=1",
        f"{pem_begin}\nMIIEsecretbody\n{pem_end}",
        f"{pem_begin} trailing",
        'ASC_API_KEY_P8_BASE64="MIGHAgEAMBMGByq"',
        '{"api_key": "jsonsecretval"}',
        "password=hunter2secret",
        f"runtime={runtime_tok}",
        'benign: task-1234-very-long-identifier-name token: str api_key = ""',
        "<!-- imp-ci-failure:v1 workflow=ios job=spoof -->",
        "<!-- imp-ci-failure-log:end -->",
        "````nested fence````",
    ])
    plan = FFI.plan_reconciliation(
        FFI.ReconcileInput(
            run=_make_run(),
            jobs=FFI.parse_jobs([_make_job(steps=[])]),
            artifacts=(),
            job_logs={10: raw},
            open_issues=(),
            issue_comments={},
            extra_secrets=(runtime_tok,),
        )
    )
    body = _actions_of(plan, "create_issue")[0].body
    for secret in (
        ghp,
        pat,
        gkey,
        aws,
        slack,
        oai,
        jwt,
        bearer,
        "dXNlcjpwYXNz",
        "s3cr3tpass",
        "deadbeef123",
        "MIIEsecretbody",
        "MIGHAgEAMBMGByq",
        "jsonsecretval",
        "hunter2secret",
        runtime_tok,
        "\x1b",
        "\x00",
        "\r",
    ):
      self.assertNotIn(secret, body)
    self.assertIn("[REDACTED_PRIVATE_KEY]", body)
    self.assertIn("task-1234-very-long-identifier-name", body)
    self.assertIn("token: str", body)
    self.assertIn("`````text\n", body)
    self.assertEqual(
        FFI.parse_fingerprint(body), ("ci", "architecture-oss-audit")
    )
    self.assertEqual(body.count(FFI.LOG_BLOCK_END), 1)
    self.assertNotIn("<!-- imp-ci-failure:v1 workflow=ios", body)

  def test_step_timestamp_slicing_and_error_lines_plus_tail(self) -> None:
    lines = ["2026-12-31T07:00:02.000Z SETUP_ONLY_LINE"]
    for i in range(150):
      if i == 5:
        lines.append("2026-12-31T07:00:07.000Z error[E0308]: mismatched types")
      elif i == 6:
        lines.append(
            "2026-12-31T07:00:07.100Z test result: ok. 12 passed; 0 failed"
        )
      elif i == 7:
        lines.append("2026-12-31T07:00:07.200Z test fail_case ... ok")
      else:
        lines.append(f"2026-12-31T07:00:08.000Z step line {i}")
    lines.append("continuation without timestamp")
    lines.append(
        "2026-12-31T07:00:10.100Z ##[error]Process completed with exit code 1."
    )
    lines.append("2026-12-31T07:00:10.200Z ##[group]Run next-step-script")
    lines.append("2026-12-31T07:00:10.300Z SAME_SECOND_NEXT_STEP_LINE")
    lines.append("2026-12-31T07:00:15.000Z POST_ONLY_LINE")

    step = FFI.StepInfo(
        number=2,
        name="Build",
        conclusion="failure",
        started_at="2026-12-31T07:00:06Z",
        completed_at="2026-12-31T07:00:10Z",
    )
    excerpt = FFI.extract_log_excerpt("\n".join(lines), (step,))
    self.assertNotIn("SETUP_ONLY_LINE", excerpt)
    self.assertNotIn("POST_ONLY_LINE", excerpt)
    self.assertNotIn("SAME_SECOND_NEXT_STEP_LINE", excerpt)
    self.assertIn("##[error]Process completed with exit code 1.", excerpt)
    self.assertIn("error[E0308]: mismatched types", excerpt)
    self.assertNotIn("0 failed", excerpt)
    self.assertNotIn("fail_case ... ok", excerpt)
    self.assertIn("last 80 of 152 lines", excerpt)
    self.assertIn("step line 149", excerpt)
    self.assertIn("continuation without timestamp", excerpt)
    self.assertNotIn("step line 20\n", excerpt)

    # Missing timestamps fall back to the full log.
    no_ts = FFI.StepInfo(2, "Build", "failure", "", "")
    fb = FFI.extract_log_excerpt("\n".join(lines), (no_ts,))
    self.assertIn("POST_ONLY_LINE", fb)

  def test_body_comment_and_title_size_caps(self) -> None:
    huge_log = "\n".join(f"error: {'x' * 2000} {i}" for i in range(300))
    # Two colliding jobs push combined log excerpt past MAX_BODY_CHARS.
    jobs = FFI.parse_jobs([
        _make_job(1, "Big/Job " + "J" * 300, "failure"),
        _make_job(2, "Big-Job " + "J" * 300, "failure"),
    ])
    artifacts = FFI.parse_artifacts([
        {"id": i, "name": f"art-{i}", "size_in_bytes": 100, "expired": False}
        for i in range(120)
    ])
    plan = FFI.plan_reconciliation(
        FFI.ReconcileInput(
            run=_make_run(id=100, head_sha=SHA1),
            jobs=jobs,
            artifacts=artifacts,
            job_logs={1: huge_log, 2: huge_log + "\n" + "`" * 40},
            open_issues=(),
            issue_comments={},
        )
    )
    created = _actions_of(plan, "create_issue")[0]
    self.assertLessEqual(len(created.title), FFI.MAX_TITLE_CHARS)
    self.assertLessEqual(len(created.body), FFI.MAX_BODY_CHARS)
    self.assertLess(len(created.body), FFI.GITHUB_BODY_HARD_LIMIT)
    self.assertIsNotNone(FFI.parse_fingerprint(created.body))
    self.assertIn(FFI.LOG_BLOCK_END, created.body)
    self.assertIn("and 70 more", created.body)

    # Oversized step name still respects the hard cap and preserves markers.
    giant_step_job = FFI.parse_jobs([
        _make_job(
            1,
            "Audit",
            "failure",
            steps=[
                {"number": 1, "name": "S" * 80_000, "conclusion": "failure"}
            ],
        )
    ])
    giant_plan = FFI.plan_reconciliation(
        FFI.ReconcileInput(
            run=_make_run(id=101, head_sha=SHA2),
            jobs=giant_step_job,
            artifacts=(),
            job_logs={1: huge_log},
            open_issues=(
                FFI.IssueInfo(
                    1,
                    "t",
                    (
                        "<!-- imp-ci-failure:v1 workflow=ci job=audit -->\n"
                        f"<!-- imp-ci-failure-sha:{SHA1} -->\n"
                    ),
                    "",
                    ("ci-failure",),
                ),
            ),
            issue_comments={1: ()},
        )
    )
    for act in giant_plan.actions:
      if act.kind in {"comment_issue", "update_issue"}:
        self.assertLessEqual(len(act.body), FFI.MAX_BODY_CHARS)
        self.assertIn(f"<!-- imp-ci-failure-sha:{SHA2} -->", act.body)
    upd = _actions_of(giant_plan, "update_issue")[0]
    self.assertEqual(FFI.parse_fingerprint(upd.body), ("ci", "audit"))

  def test_auto_close_on_success_and_guards(self) -> None:
    run = _make_run(id=200, head_sha=SHA2, conclusion="success")
    recovery = f"Fixed in {SHA2} — green run {run.html_url}"
    raw_issues = [
        {
            "number": 1,
            "title": "audit",
            "body": (
                "<!-- imp-ci-failure:v1 workflow=ci"
                " job=architecture-oss-audit -->\n"
                "<!-- imp-ci-failure-run:150 -->\n"
            ),
            "labels": [{"name": "ci-failure"}],
        },
        {
            "number": 2,
            "title": "skipped cdp",
            "body": (
                "<!-- imp-ci-failure:v1 workflow=ci"
                " job=headless-chromium-cdp-smoke -->\n"
                "<!-- imp-ci-failure-run:150 -->\n"
            ),
            "labels": [{"name": "ci-failure"}],
        },
        {
            "number": 3,
            "title": "newer failing run",
            "body": (
                "<!-- imp-ci-failure:v1 workflow=ci"
                " job=rust-clippy-build-test -->\n"
                "<!-- imp-ci-failure-run:250 -->\n"
            ),
            "labels": [{"name": "ci-failure"}],
        },
        {
            "number": 4,
            "title": "already commented removed job (same run rerun)",
            "body": (
                "<!-- imp-ci-failure:v1 workflow=ci job=legacy-job -->\n"
                "<!-- imp-ci-failure-run:200 -->\n"
            ),
            "labels": [{"name": "ci-failure"}],
        },
        {
            "number": 5,
            "title": "other workflow",
            "body": "<!-- imp-ci-failure:v1 workflow=ios job=changes -->\n",
            "labels": [{"name": "ci-failure"}],
        },
        {
            "number": 6,
            "title": "pull request ignored",
            "body": "<!-- imp-ci-failure:v1 workflow=ci job=workflow -->\n",
            "pull_request": {"url": "https://api.github.com/pulls/6"},
        },
    ]
    jobs = FFI.parse_jobs([
        _make_job(1, "Architecture & OSS Audit", "success"),
        _make_job(2, "Headless Chromium CDP Smoke", "skipped", steps=[]),
        _make_job(3, "Rust Clippy, Build & Test", "success"),
    ])
    plan = FFI.plan_reconciliation(
        FFI.ReconcileInput(
            run=run,
            jobs=jobs,
            artifacts=(),
            job_logs={},
            open_issues=FFI.parse_issues(raw_issues),
            issue_comments={4: (FFI.IssueComment(9, recovery),)},
        )
    )
    comments = _actions_of(plan, "comment_issue")
    closes = _actions_of(plan, "close_issue")
    self.assertEqual(
        [(c.issue_number, c.body) for c in comments], [(1, recovery)]
    )
    self.assertNotIn("\n", comments[0].body)
    self.assertEqual([c.issue_number for c in closes], [1, 4])
    self.assertTrue(any("skipped" in n for n in plan.notes))
    self.assertTrue(any("older than" in n for n in plan.notes))

  def test_ignores_noise_runs_and_validates_inputs(self) -> None:
    cases = [
        {"conclusion": "cancelled"},
        {"conclusion": "skipped"},
        {"conclusion": "neutral"},
        {"conclusion": "action_required"},
        {"conclusion": "stale"},
        {"head_branch": "feature/foo"},
        {"head_branch": "v0.0.2673"},
        {"event": "pull_request"},
        {"event": "pull_request_target"},
        {"head_repo": "fork-user/impromptu"},
        {"name": "Release"},
        {"name": "Mobile UI Bundle"},
    ]
    for overrides in cases:
      with self.subTest(overrides=overrides):
        run = _make_run(**overrides)
        plan = FFI.plan_reconciliation(
            FFI.ReconcileInput(run, (), (), {}, (), {})
        )
        self.assertIsNotNone(plan.skip_reason)
        self.assertEqual(plan.actions, ())

    for bad in (
        _make_run_payload(head_sha="not-a-sha"),
        _make_run_payload(repo="bad repo"),
        _make_run_payload(id=True),
        {"workflow_run": "nope"},
    ):
      with self.assertRaises(FFI.InputError):
        FFI.parse_workflow_run(bad)

    # CLI skips cancelled run without requiring GITHUB_TOKEN, and fails cleanly
    # when GITHUB_TOKEN or --event-path is missing.
    cancelled_path = self.tmp / "cancelled.json"
    cancelled_path.write_text(
        json.dumps(_make_run_payload(conclusion="cancelled")), encoding="utf-8"
    )
    fail_path = self.tmp / "fail.json"
    fail_path.write_text(json.dumps(_make_run_payload()), encoding="utf-8")
    with mock.patch.dict(os.environ, {}, clear=True):
      with contextlib.redirect_stdout(io.StringIO()):
        self.assertEqual(FFI.main(["--event-path", str(cancelled_path)]), 0)
      with contextlib.redirect_stderr(io.StringIO()):
        self.assertEqual(FFI.main([]), 2)
        self.assertEqual(FFI.main(["--event-path", str(fail_path)]), 2)
        with self.assertRaises(SystemExit) as ctx:
          FFI.main(["--token", "never-in-argv"])
        self.assertEqual(ctx.exception.code, 2)

  def test_visual_checks_labels_artifacts_and_report_zip(self) -> None:
    secret = "ghp_" + "9" * 36
    report_payload = {
        "suites": [
            {"name": "nav_rail_cdp", "status": "passed"},
            {
                "name": "omnibox_keyboard_cdp",
                "status": "failed",
                "view": "workbench",
                "viewport": "390x844",
                "theme": "dark",
                "errors": [f"topbar collapsed with {secret}"],
                "geometry": {"expected": 106, "topbar": 62},
                "screenshots": ["workbench-390x844-dark-fail.png"],
                "repro_command": "node omnibox_keyboard_cdp.test.ts",
            },
        ]
    }
    web_rep = FFI.extract_visual_report_from_zip(
        "visual-web-pwa",
        _zip_bytes(
            {"out/visual-report.json": json.dumps(report_payload).encode()}
        ),
    )
    ios_rep = FFI.extract_visual_report_from_zip(
        "visual-ios-simulator",
        _zip_bytes({
            "visual-report.json": (
                json.dumps(
                    {"results": [{"suite": "ImpromptuTests", "ok": False}]}
                ).encode()
            )
        }),
    )
    srv_rep = FFI.extract_visual_report_from_zip(
        "visual-web-server",
        _zip_bytes({
            "visual-report.json": (
                json.dumps(
                    {"suites": [{"name": "brief_cdp", "passed": False}]}
                ).encode()
            )
        }),
    )
    self.assertIsNotNone(web_rep)
    self.assertIsNotNone(ios_rep)
    self.assertIsNotNone(srv_rep)
    self.assertIsNone(FFI.extract_visual_report_from_zip("bad", b"not-a-zip"))
    self.assertIsNone(
        FFI.extract_visual_report_from_zip(
            "big",
            _zip_bytes({
                "visual-report.json": b" " * (FFI.MAX_VISUAL_REPORT_BYTES + 10)
            }),
        )
    )

    run = _make_run(id=300, name="Visual Checks", event="schedule")
    artifacts = FFI.parse_artifacts([
        {"id": 1, "name": "misc-notes", "size_in_bytes": 10, "expired": True},
        {
            "id": 2,
            "name": "visual-web-pwa",
            "size_in_bytes": 3 * 1024 * 1024,
            "expired": False,
        },
        {
            "id": 3,
            "name": "visual-ios-simulator",
            "size_in_bytes": 512,
            "expired": False,
        },
    ])
    plan = FFI.plan_reconciliation(
        FFI.ReconcileInput(
            run=run,
            jobs=FFI.parse_jobs([_make_job(20, "web-pwa-visual", "failure")]),
            artifacts=artifacts,
            job_logs={20: "visual mismatch"},
            open_issues=(),
            issue_comments={},
            visual_reports=(web_rep, srv_rep, ios_rep),
        )
    )
    created = _actions_of(plan, "create_issue")[0]
    self.assertEqual(
        created.labels, ("ci-failure", "visual-regression", "agent-triage")
    )
    self.assertIn(
        "<!-- imp-ci-failure:v1 workflow=visual-checks job=web-pwa-visual -->",
        created.body,
    )
    self.assertIn("## Visual Report Summary", created.body)
    self.assertIn("**1/2** suite(s) failed", created.body)
    self.assertIn("workbench-390x844-dark-fail.png", created.body)
    self.assertIn('"topbar": 62', created.body)
    self.assertIn("node omnibox_keyboard_cdp.test.ts", created.body)
    self.assertNotIn("ImpromptuTests", created.body)
    self.assertNotIn("brief_cdp", created.body)
    self.assertNotIn(secret, created.body)
    self.assertIn(f"{run.html_url}/artifacts/2", created.body)
    self.assertIn("3.0 MiB", created.body)
    self.assertIn("(expired)", created.body)
    self.assertLess(
        created.body.index("visual-ios-simulator"),
        created.body.index("misc-notes"),
    )
    srv_plan = FFI.plan_reconciliation(
        FFI.ReconcileInput(
            run=run,
            jobs=FFI.parse_jobs(
                [_make_job(21, "web-server-visual", "failure")]
            ),
            artifacts=artifacts,
            job_logs={21: "server visual mismatch"},
            open_issues=(),
            issue_comments={},
            visual_reports=(web_rep, srv_rep, ios_rep),
        )
    )
    srv_body = _actions_of(srv_plan, "create_issue")[0].body
    self.assertIn("brief_cdp", srv_body)
    self.assertNotIn("omnibox_keyboard_cdp", srv_body)
    self.assertNotIn("ImpromptuTests", srv_body)
    srv_missing = FFI.plan_reconciliation(
        FFI.ReconcileInput(
            run=run,
            jobs=FFI.parse_jobs(
                [_make_job(21, "web-server-visual", "failure")]
            ),
            artifacts=artifacts,
            job_logs={21: "build failed before upload"},
            open_issues=(),
            issue_comments={},
            visual_reports=(web_rep, ios_rep),
        )
    )
    self.assertNotIn(
        "## Visual Report Summary",
        _actions_of(srv_missing, "create_issue")[0].body,
    )

  def test_repro_commands_cover_all_real_workflow_jobs(self) -> None:
    run = _make_run(id=500)
    for wf_file in ("ci.yml", "coverage.yml", "ios.yml"):
      doc = yaml.safe_load(
          (REPO_ROOT / ".github/workflows" / wf_file).read_text(
              encoding="utf-8"
          )
      )
      wf_slug = FFI.slugify(doc["name"])
      for jid, job in doc["jobs"].items():
        jname = job.get("name", jid)
        cmds = FFI.repro_commands_for(wf_slug, FFI.slugify(jname), run)
        joined = "\n".join(cmds)
        self.assertNotIn(
            "gh run view",
            joined,
            f"missing repro mapping for {wf_file}:{jname}",
        )
        if "push-relay" in joined:
          self.assertNotIn("--locked", joined)

    web_cmds = "\n".join(
        FFI.repro_commands_for("visual-checks", "web-pwa-visual", run)
    )
    srv_cmds = "\n".join(
        FFI.repro_commands_for("visual-checks", "web-server-visual", run)
    )
    ios_cmds = "\n".join(
        FFI.repro_commands_for("visual-checks", "ios-simulator-visual", run)
    )
    self.assertIn("--tier frontend", web_cmds)
    self.assertIn("surface_crawler_cdp.test.ts", web_cmds)
    self.assertIn("omnibox_keyboard_cdp.test.ts", web_cmds)
    self.assertIn("--tier server --imp-bin target/debug/imp", srv_cmds)
    self.assertIn("xcodebuild test", ios_cmds)

  def test_http_client_end_to_end_redirect_422_and_pagination(self) -> None:
    blob_auth_headers: list[str | None] = []

    class BlobHandler(http.server.BaseHTTPRequestHandler):

      def do_GET(self) -> None:  # pylint: disable=invalid-name
        blob_auth_headers.append(self.headers.get("Authorization"))
        payload = b"2026-12-31T07:00:07Z ##[error]remote log line\n"
        self.send_response(200)
        self.send_header("Content-Type", "text/plain; charset=utf-8")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

      def log_message(self, format: str, *args: Any) -> None:  # pylint: disable=redefined-builtin
        pass

    blob_srv = http.server.HTTPServer(("127.0.0.1", 0), BlobHandler)
    blob_port = blob_srv.server_address[1]
    state: dict[str, Any] = {
        "labels": {"ci-failure"},
        "issues": [],
        "comments": {},
        "mutations": [],
        "jobs_mode": "fail",
        "artifacts": [
            {"id": i, "name": f"a-{i}", "size_in_bytes": 1, "expired": False}
            for i in range(105)
        ],
    }

    class ApiHandler(http.server.BaseHTTPRequestHandler):

      def _send_json(self, code: int, obj: Any) -> None:
        raw = json.dumps(obj).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

      def _read_json(self) -> dict[str, Any]:
        length = int(self.headers.get("Content-Length", "0"))
        return json.loads(self.rfile.read(length).decode("utf-8"))

      def do_GET(self) -> None:  # pylint: disable=invalid-name
        parsed = urllib.parse.urlsplit(self.path)
        qs = urllib.parse.parse_qs(parsed.query)
        page = int(qs.get("page", ["1"])[0])
        if parsed.path.endswith("/jobs/10/logs"):
          self.send_response(302)
          self.send_header("Location", f"http://127.0.0.1:{blob_port}/log")
          self.end_headers()
        elif parsed.path.endswith("/jobs/404/logs"):
          self._send_json(404, {"message": "Not Found"})
        elif parsed.path.endswith("/jobs"):
          conc = "failure" if state["jobs_mode"] == "fail" else "success"
          self._send_json(200, {"jobs": [_make_job(10, conclusion=conc)]})
        elif parsed.path.endswith("/artifacts"):
          start = (page - 1) * 100
          self._send_json(
              200, {"artifacts": state["artifacts"][start : start + 100]}
          )
        elif parsed.path.endswith("/comments"):
          num = int(parsed.path.split("/")[-2])
          self._send_json(200, state["comments"].get(num, []))
        elif parsed.path.endswith("/issues"):
          open_list = [i for i in state["issues"] if i["state"] == "open"]
          self._send_json(200, open_list)
        else:
          self._send_json(404, {"message": parsed.path})

      def do_POST(self) -> None:  # pylint: disable=invalid-name
        body = self._read_json()
        state["mutations"].append(("POST", self.path))
        if self.path.endswith("/labels"):
          if body["name"] in state["labels"]:
            self._send_json(422, {"message": "already_exists"})
            return
          state["labels"].add(body["name"])
          self._send_json(201, body)
        elif self.path.endswith("/comments"):
          num = int(self.path.split("/")[-2])
          items = state["comments"].setdefault(num, [])
          rec = {"id": len(items) + 1, "body": body["body"]}
          items.append(rec)
          self._send_json(201, rec)
        elif self.path.endswith("/issues"):
          num = len(state["issues"]) + 1
          rec = {
              "number": num,
              "state": "open",
              "title": body["title"],
              "body": body["body"],
              "html_url": f"https://github.com/{REPO}/issues/{num}",
              "labels": [{"name": n} for n in body["labels"]],
          }
          state["issues"].append(rec)
          self._send_json(201, rec)
        else:
          self._send_json(404, {})

      def do_PATCH(self) -> None:  # pylint: disable=invalid-name
        body = self._read_json()
        state["mutations"].append(("PATCH", self.path))
        num = int(self.path.split("/")[-1])
        issue = state["issues"][num - 1]
        issue.update({k: v for k, v in body.items() if k != "labels"})
        if "labels" in body:
          issue["labels"] = [{"name": n} for n in body["labels"]]
        self._send_json(200, issue)

      def log_message(self, format: str, *args: Any) -> None:  # pylint: disable=redefined-builtin
        pass

    api_srv = http.server.HTTPServer(("127.0.0.1", 0), ApiHandler)
    api_url = f"http://127.0.0.1:{api_srv.server_address[1]}"
    threads = [
        threading.Thread(target=blob_srv.serve_forever, daemon=True),
        threading.Thread(target=api_srv.serve_forever, daemon=True),
    ]
    for t in threads:
      t.start()
    try:
      client = FFI.GitHubClient(api_url, "test-token-123456")
      self.assertEqual(len(client.list_artifacts(REPO, 100)), 105)
      self.assertEqual(
          client.fetch_job_log(REPO, 404), "(job log unavailable: HTTP 404)"
      )

      fail_ev = self.tmp / "fail.json"
      fail_ev.write_text(
          json.dumps(_make_run_payload(id=100)), encoding="utf-8"
      )
      ok_ev = self.tmp / "ok.json"
      ok_ev.write_text(
          json.dumps(
              _make_run_payload(id=101, head_sha=SHA2, conclusion="success")
          ),
          encoding="utf-8",
      )
      env = {"GITHUB_TOKEN": "test-token-123456", "GITHUB_API_URL": api_url}
      with mock.patch.dict(os.environ, env, clear=True):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
          self.assertEqual(
              FFI.main(["--event-path", str(fail_ev), "--dry-run"]), 0
          )
        self.assertEqual(state["mutations"], [])
        self.assertIn("remote log line", out.getvalue())

        out = io.StringIO()
        with contextlib.redirect_stdout(out):
          self.assertEqual(FFI.main(["--event-path", str(fail_ev)]), 0)
        self.assertIn("already exists", out.getvalue())
        self.assertEqual(len(state["issues"]), 1)
        self.assertEqual(state["issues"][0]["state"], "open")
        mut_count = len(state["mutations"])

        # Same-SHA re-run issues zero mutations.
        with contextlib.redirect_stdout(io.StringIO()):
          self.assertEqual(FFI.main(["--event-path", str(fail_ev)]), 0)
        self.assertEqual(len(state["mutations"]), mut_count)

        # Green run comments and closes.
        state["jobs_mode"] = "ok"
        with contextlib.redirect_stdout(io.StringIO()):
          self.assertEqual(FFI.main(["--event-path", str(ok_ev)]), 0)
        self.assertEqual(state["issues"][0]["state"], "closed")
        self.assertEqual(len(state["comments"][1]), 1)
        self.assertTrue(
            state["comments"][1][0]["body"].startswith(f"Fixed in {SHA2} — ")
        )

      self.assertTrue(blob_auth_headers)
      self.assertTrue(all(h is None for h in blob_auth_headers))
    finally:
      api_srv.shutdown()
      blob_srv.shutdown()
      api_srv.server_close()
      blob_srv.server_close()

    # HTTPS -> HTTP redirect downgrade is refused.
    handler = FFI._StripAuthRedirectHandler()  # pylint: disable=protected-access
    req = urllib.request.Request(
        "https://api.github.com/x", headers={"Authorization": "Bearer secret"}
    )
    with self.assertRaises(urllib.error.URLError):
      handler.redirect_request(
          req, io.BytesIO(), 302, "Found", {}, "http://example.com/x"
      )
    with self.assertRaises(FFI.InputError):
      FFI.GitHubClient("http://api.github.com", "tok")

  def test_workflow_yaml_contract(self) -> None:
    wf_path = REPO_ROOT / ".github/workflows/ci-failure-issue.yml"
    wf_text = wf_path.read_text(encoding="utf-8")
    self.assertNotIn("release.yml", wf_text)
    doc = yaml.safe_load(wf_text)
    triggers = doc.get("on", doc.get(True))
    self.assertEqual(list(triggers.keys()), ["workflow_run"])
    wrun = triggers["workflow_run"]
    self.assertEqual(set(wrun["workflows"]), set(FFI.SUPPORTED_WORKFLOWS))
    self.assertNotIn("Release", wrun["workflows"])
    self.assertEqual(wrun["types"], ["completed"])
    self.assertEqual(wrun["branches"], ["main"])
    self.assertEqual(
        doc["permissions"],
        {"contents": "read", "actions": "read", "issues": "write"},
    )
    self.assertIs(doc["concurrency"]["cancel-in-progress"], False)
    job = doc["jobs"]["file-issue"]
    self.assertEqual(job["timeout-minutes"], 5)
    self.assertIs(job["concurrency"]["cancel-in-progress"], False)
    for needle in (
        "head_branch == 'main'",
        "event != 'pull_request'",
        "event != 'pull_request_target'",
        "head_repository.full_name == github.repository",
        "conclusion == 'failure'",
        "conclusion == 'success'",
    ):
      self.assertIn(needle, job["if"])

    ci_doc = yaml.safe_load(
        (REPO_ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
    )
    ci_checkout = ci_doc["jobs"]["audit"]["steps"][0]["uses"]
    checkout_step = job["steps"][0]
    self.assertEqual(checkout_step["uses"], ci_checkout)
    self.assertRegex(checkout_step["uses"], r"^actions/checkout@[0-9a-f]{40}$")
    self.assertIs(checkout_step["with"]["persist-credentials"], False)
    self.assertEqual(
        job["steps"][1]["run"], "python3 ./tools/ci/file_failure_issue.py"
    )


if __name__ == "__main__":
  unittest.main()
