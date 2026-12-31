#!/usr/bin/env python3
"""Release-decoupled, idempotent GitHub Issue filer for CI and visual checks.

Triggered by ``.github/workflows/ci-failure-issue.yml`` on ``workflow_run``
completion for ``main`` runs of ``CI``, ``Coverage & Assurance``, ``iOS``, and
``Visual Checks``. Uses Python's standard library only so it runs immediately on
GitHub Actions runners without compiling Cargo, even when Rust builds fail.
"""

from __future__ import annotations

import argparse
from collections.abc import Mapping, Sequence
import dataclasses
import datetime
import difflib
import io
import json
import os
import pathlib
import re
import shlex
import sys
import time
from typing import Any, Literal
import urllib.error
import urllib.parse
import urllib.request
import zipfile
import zlib

SUPPORTED_WORKFLOWS = frozenset({
    "CI",
    "Coverage & Assurance",
    "iOS",
    "Visual Checks",
})
VISUAL_WORKFLOW_SLUG = "visual-checks"
TARGET_BRANCH = "main"
IGNORED_EVENTS = frozenset({
    "pull_request",
    "pull_request_target",
    "pull_request_review",
    "pull_request_review_comment",
})
HANDLED_RUN_CONCLUSIONS = frozenset({"failure", "success"})
FAILED_JOB_CONCLUSIONS = frozenset({"failure", "timed_out", "startup_failure"})
SKIPPED_JOB_CONCLUSIONS = frozenset({"skipped", "cancelled", "neutral"})

LABEL_CI_FAILURE = "ci-failure"
LABEL_AGENT_TRIAGE = "agent-triage"
LABEL_VISUAL_REGRESSION = "visual-regression"
LABEL_SPECS: dict[str, tuple[str, str]] = {
    LABEL_CI_FAILURE: (
        "d73a4a",
        "Automated GitHub Actions failure on main",
    ),
    LABEL_AGENT_TRIAGE: (
        "0e8a16",
        "Structured failure ready for automated agent diagnosis and fix",
    ),
    LABEL_VISUAL_REGRESSION: (
        "fbca04",
        "Automated visual or layout check regression on main",
    ),
}

GITHUB_BODY_HARD_LIMIT = 65_536
MAX_BODY_CHARS = 60_000
MAX_TITLE_CHARS = 240
MAX_SLUG_CHARS = 80
MAX_LOG_TAIL_BYTES = 4 * 1024 * 1024
MAX_LOG_STREAM_BYTES = 32 * 1024 * 1024
MAX_VISUAL_ARTIFACT_BYTES = 25 * 1024 * 1024
MAX_VISUAL_ARTIFACTS = 6
MAX_VISUAL_REPORT_BYTES = 1024 * 1024
MAX_VISUAL_FAILURES = 20
MAX_ARTIFACTS_LISTED = 50
MAX_TAIL_LINES = 80
MAX_ERROR_LINES = 25
MAX_LINE_CHARS = 500
MAX_DIFF_LINES = 120
MAX_PAGES = 20
HTTP_TIMEOUT_SECONDS = 30
READ_CHUNK_BYTES = 64 * 1024

LOG_BLOCK_START = "<!-- imp-ci-failure-log:start -->"
LOG_BLOCK_END = "<!-- imp-ci-failure-log:end -->"
TRUNCATION_NOTICE = "\n\n_Output truncated to fit GitHub's issue size limit._"

_REPO_RE = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")
_SHA_RE = re.compile(r"^[0-9a-fA-F]{7,64}$")
_SLUG_NON_ALNUM_RE = re.compile(r"[^a-z0-9]+")
_FINGERPRINT_RE = re.compile(
    r"<!--\s*imp-ci-failure:v1\s+workflow=([a-z0-9-]+)\s+job=([a-z0-9-]+)\s*-->"
)
_SHA_MARKER_RE = re.compile(r"<!--\s*imp-ci-failure-sha:([0-9a-f]{7,64})\s*-->")
_FIRST_SHA_MARKER_RE = re.compile(
    r"<!--\s*imp-ci-failure-first-sha:([0-9a-f]{7,64})\s*-->"
)
_RUN_MARKER_RE = re.compile(r"<!--\s*imp-ci-failure-run:([0-9]+)\s*-->")
_MARKER_SPOOF_RE = re.compile(r"<!--\s*imp-ci-failure", re.IGNORECASE)
_BACKTICK_RUN_RE = re.compile(r"`+")

_ANSI_RE = re.compile(
    r"\x1b\[[0-?]*[ -/]*[@-~]"
    r"|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)"
    r"|\x1b[@-Z\\-_]"
)
_CTRL_RE = re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]")
_GHA_TS_LINE_RE = re.compile(
    r"^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2})(?:\.\d+)?Z\s?(.*)$"
)
_ERROR_LINE_RE = re.compile(
    r"(?:##\[error\]"
    r"|\berror(?:\[E\d+\])?:"
    r"|\bfatal:"
    r"|\bpanicked at\b"
    r"|\bAssertionError\b"
    r"|Traceback \(most recent call last\):"
    r"|\bFAIL(?:ED)?\b"
    r"|\*\*\s*(?:BUILD|TEST|ARCHIVE)\s+FAILED\s*\*\*"
    r"|Test Case .* failed"
    r"|^\s*[✗✖×]\s)",
    re.IGNORECASE,
)
_NON_ERROR_LINE_RE = re.compile(
    r"(?:\btest result:\s*ok\b"
    r"|\b0 failed\b"
    r"|\bfail\s+0\b"
    r"|\bfailures?:\s*0\b"
    r"|\.\.\.\s*ok\s*$)",
    re.IGNORECASE,
)

_SECRET_KEY_NAMES = (
    r"token|secret|password|passwd|api_key|private_key|access_key"
    r"|auth_key|key_p8|key_p8_base64|signing_key"
)
_SECRET_PATTERNS: tuple[tuple[re.Pattern[str], str], ...] = (
    (
        re.compile(
            r"-{5}BEGIN (?:[A-Z0-9 ]+ )?PRIVATE KEY-{5}"
            r"[\s\S]*?"
            r"-{5}END (?:[A-Z0-9 ]+ )?PRIVATE KEY-{5}"
        ),
        "[REDACTED_PRIVATE_KEY]",
    ),
    (
        re.compile(r"-{5}BEGIN (?:[A-Z0-9 ]+ )?PRIVATE KEY-{5}[^\n]*"),
        "[REDACTED_PRIVATE_KEY]",
    ),
    (
        re.compile(
            r"(?<![A-Za-z0-9_])"
            r"(?:gh[pousr]_[A-Za-z0-9]{20,}"
            r"|github_pat_[A-Za-z0-9_]{20,}"
            r"|AIza[0-9A-Za-z_-]{35}"
            r"|(?:AKIA|ASIA)[0-9A-Z]{16}"
            r"|xox[baprs]-[0-9]{10,}-[0-9A-Za-z-]+"
            r"|eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,})"
        ),
        "[REDACTED]",
    ),
    (
        re.compile(r"(?<![A-Za-z0-9_-])sk-(?:ant-|proj-)?[A-Za-z0-9_-]{20,}"),
        "[REDACTED]",
    ),
    (
        re.compile(
            r"(\bauthorization\s*:\s*(?:bearer|basic|token)\s+)"
            r"[A-Za-z0-9._~+/=-]+",
            re.IGNORECASE,
        ),
        r"\1[REDACTED]",
    ),
    (
        re.compile(
            r"(\bbearer\s+)[A-Za-z0-9._~+/=-]{20,}",
            re.IGNORECASE,
        ),
        r"\1[REDACTED]",
    ),
    (
        re.compile(r"(https?://)([^/\s:@]+:[^/\s@]+)@", re.IGNORECASE),
        r"\1[REDACTED]@",
    ),
    (
        re.compile(
            r"([?&](?:token|access_token|api_key|sig|signature"
            r"|x-amz-signature|x-amz-security-token)=)[^&\s\"'<>]+",
            re.IGNORECASE,
        ),
        r"\1[REDACTED]",
    ),
    (
        re.compile(
            rf"\b([A-Za-z0-9_]*(?:{_SECRET_KEY_NAMES}))"
            r"([\"']?\s*[:=]\s*)([\"'])(?!\[REDACTED\])[^\"'\n]{4,}\3",
            re.IGNORECASE,
        ),
        r"\1\2\3[REDACTED]\3",
    ),
    (
        re.compile(
            rf"\b([A-Za-z0-9_]*(?:{_SECRET_KEY_NAMES}))"
            r"(\s*[:=]\s*)"
            r"(?!(?:true|false|null|none|str|string|int|bool"
            r"|\[REDACTED\]|\*+)(?:\s|$))"
            r"[^\s\"'`,;)}\]<>]{6,}",
            re.IGNORECASE,
        ),
        r"\1\2[REDACTED]",
    ),
)

_DIAGNOSTIC_ARTIFACT_PREFIXES = (
    "visual-",
    "coverage-",
    "assurance-",
    "mutants-",
    "ios-sim-",
    "ios-",
)

_REPRO_RULES: tuple[tuple[str, tuple[str, ...], tuple[str, ...]], ...] = (
    (
        "ci",
        ("audit",),
        (
            "./tools/verify/doctor.sh --strict",
            "python3 ./tools/verify/platform_contract_parity_test.py",
            "./tools/verify/verify_cloud_templates.sh --self-test",
            "./tools/verify/pre_push_audit.sh --skip-tests",
        ),
    ),
    (
        "ci",
        ("frontend", "typescript"),
        (
            "./clients/web/scripts/build_frontend.sh --check",
            (
                "./clients/mobile/scripts/sync_web.sh"
                " --dist /tmp/imp-zone-a-dist --out /tmp/imp-zone-a-www"
            ),
            (
                "IMP_REQUIRE_CDP=1 node --experimental-strip-types"
                " --no-warnings"
                " packages/workbench/ui/tests/omnibox_keyboard_cdp.test.ts"
            ),
            (
                "IMP_REQUIRE_CDP=1 IMP_MOBILE_WWW_DIR=/tmp/imp-zone-a-www"
                " node --experimental-strip-types --no-warnings"
                " clients/mobile/tests/zone_a_viewport_cdp.test.ts"
            ),
        ),
    ),
    (
        "ci",
        ("push-relay",),
        (
            (
                "cargo clippy --manifest-path"
                " clients/mobile/push-relay/Cargo.toml"
                " --all-targets -- -D warnings"
            ),
            "cargo test --manifest-path clients/mobile/push-relay/Cargo.toml",
        ),
    ),
    (
        "ci",
        ("rust", "clippy"),
        (
            (
                "CARGO_PROFILE_DEV_OPT_LEVEL=1 cargo clippy --workspace"
                " --all-targets -- -D warnings"
            ),
            "CARGO_PROFILE_DEV_OPT_LEVEL=1 ./tools/verify/test.sh",
        ),
    ),
    (
        "ci",
        ("cdp", "chromium"),
        (
            (
                "cargo build -p impromptu_store --features sqlite"
                " --bin impromptu-store"
            ),
            (
                "cargo build -p impromptu_skills --bin impromptu-skills"
                " -p impromptu_tape --bin impromptu-tape"
                " -p impromptu_feedback --bin impromptu-feedback"
                " -p impromptu_models --bin impromptu-models"
            ),
            (
                "cargo test -p impromptu_ui --test ui_cdp_core_test"
                " --test ui_cdp_feedback_test --test ui_cdp_layout_test"
                " --test impromptu_ui_test -- --test-threads=2"
            ),
        ),
    ),
    (
        "coverage-assurance",
        ("invariants", "variants", "fuzz"),
        (
            (
                'IMP_UI_ASSETS_ROOT="${PWD}" node --experimental-strip-types'
                " --no-warnings --test clients/web/tests/invariants.test.ts"
            ),
            (
                'IMP_REQUIRE_CDP=1 IMP_UI_ASSETS_ROOT="${PWD}" node'
                " --experimental-strip-types --no-warnings --test"
                " --test-timeout=180000"
                " clients/web/tests/surface_crawler_cdp.test.ts"
            ),
            "cargo test --manifest-path tools/fuzz/Cargo.toml --lib",
            "./tools/verify/coverage.sh --surface --assurance --check-ratchet",
        ),
    ),
    (
        "coverage-assurance",
        ("mutation", "mutants"),
        (
            (
                "REQUIRE_CARGO_MUTANTS=1 ./tools/verify/mutants.sh"
                " --all-features --timeout 120"
            ),
        ),
    ),
    (
        "coverage-assurance",
        ("coverage", "ratchet"),
        (
            "./tools/verify/test_coverage.sh",
            "./tools/verify/coverage.sh --all --check-ratchet",
        ),
    ),
    (
        "ios",
        ("changes", "version-sync"),
        (
            (
                "python3 ./clients/mobile/scripts/release_meta.py check-sync"
                " --root ."
            ),
        ),
    ),
    (
        "ios",
        ("bundle", "build-and-test", "contract"),
        (
            (
                "python3 ./clients/mobile/scripts/sync_theme.py"
                " --root . --check --check-bundle"
            ),
            "cargo test --manifest-path clients/mobile/rust/Cargo.toml",
            (
                "cargo test --manifest-path clients/mobile/rust/Cargo.toml"
                " --features demo"
            ),
            (
                "./clients/mobile/tests/ios_dev_run_test.sh"
                " && ./clients/mobile/tests/mobile_release_test.sh"
                " && ./clients/mobile/tests/ota_bundle_publish_test.sh"
                " && ./clients/mobile/tests/theme_parity_test.sh"
            ),
            "python3 ./clients/mobile/scripts/sync_theme_test.py",
            (
                "node --experimental-strip-types --no-warnings"
                " ./clients/mobile/tests/zone_a.test.ts"
            ),
            (
                "node --experimental-strip-types --no-warnings"
                " ./clients/mobile/tests/multi_user_m61.test.ts"
            ),
        ),
    ),
    (
        "ios",
        ("testflight",),
        (
            "swift test --package-path clients/mobile/ios",
            (
                "xcodebuild build"
                " -project clients/mobile/ios/Impromptu.xcodeproj"
                " -scheme Impromptu -configuration Debug -sdk iphonesimulator"
                " -destination 'generic/platform=iOS Simulator'"
                " ARCHS=arm64 CODE_SIGNING_ALLOWED=NO"
            ),
            (
                "# Signing/upload runs only in CI; inspect"
                " clients/mobile/ios/scripts/archive_testflight.sh if"
                " archiving failed."
            ),
        ),
    ),
    (
        "ios",
        ("simulator", "swift"),
        (
            "swift test --package-path clients/mobile/ios",
            (
                "xcodebuild build"
                " -project clients/mobile/ios/Impromptu.xcodeproj"
                " -scheme Impromptu -configuration Debug -sdk iphonesimulator"
                " -destination 'generic/platform=iOS Simulator'"
                " ARCHS=arm64 CODE_SIGNING_ALLOWED=NO"
            ),
        ),
    ),
    (
        VISUAL_WORKFLOW_SLUG,
        ("ios", "simulator"),
        (
            "swift test --package-path clients/mobile/ios",
            (
                "xcodebuild test"
                " -project clients/mobile/ios/Impromptu.xcodeproj"
                " -scheme Impromptu -sdk iphonesimulator"
                " -destination 'platform=iOS Simulator,name=iPhone 16 Pro'"
                " -only-testing:ImpromptuTests CODE_SIGNING_ALLOWED=NO"
            ),
        ),
    ),
    (
        VISUAL_WORKFLOW_SLUG,
        ("server",),
        (
            "cargo build -p impromptu --bin imp",
            (
                "IMP_REQUIRE_CDP=1 IMP_VISUAL_OUT_DIR=/tmp/imp-visual"
                " ./tools/verify/visual_checks.sh --tier server"
                " --imp-bin target/debug/imp"
            ),
        ),
    ),
    (
        VISUAL_WORKFLOW_SLUG,
        ("web", "pwa", "visual", "workflow"),
        (
            (
                "IMP_REQUIRE_CDP=1 IMP_VISUAL_OUT_DIR=/tmp/imp-visual"
                " ./tools/verify/visual_checks.sh --tier frontend"
            ),
            "# Single-suite checks:",
            (
                'IMP_REQUIRE_CDP=1 IMP_UI_ASSETS_ROOT="${PWD}" node'
                " --experimental-strip-types --no-warnings --test"
                " --test-timeout=180000"
                " clients/web/tests/surface_crawler_cdp.test.ts"
            ),
            (
                "IMP_REQUIRE_CDP=1 node --experimental-strip-types"
                " --no-warnings"
                " packages/workbench/ui/tests/omnibox_keyboard_cdp.test.ts"
            ),
        ),
    ),
)


ActionKind = Literal[
    "ensure_label",
    "create_issue",
    "update_issue",
    "comment_issue",
    "close_issue",
]


@dataclasses.dataclass(frozen=True)
class StepInfo:
  number: int
  name: str
  conclusion: str
  started_at: str
  completed_at: str


@dataclasses.dataclass(frozen=True)
class JobInfo:
  id: int
  name: str
  conclusion: str
  html_url: str
  started_at: str
  completed_at: str
  steps: tuple[StepInfo, ...]

  def failed_steps(self) -> tuple[StepInfo, ...]:
    return tuple(
        s for s in self.steps if s.conclusion in FAILED_JOB_CONCLUSIONS
    )


@dataclasses.dataclass(frozen=True)
class ArtifactInfo:
  id: int
  name: str
  size_in_bytes: int
  expired: bool
  archive_download_url: str


@dataclasses.dataclass(frozen=True)
class WorkflowRun:
  """Validated metadata for a completed GitHub Actions workflow run."""

  id: int
  name: str
  head_sha: str
  head_branch: str
  html_url: str
  conclusion: str
  event: str
  repository: str
  head_repository: str
  run_started_at: str
  updated_at: str
  run_attempt: int


@dataclasses.dataclass(frozen=True)
class IssueComment:
  id: int
  body: str


@dataclasses.dataclass(frozen=True)
class IssueInfo:
  number: int
  title: str
  body: str
  html_url: str
  labels: tuple[str, ...]


@dataclasses.dataclass(frozen=True)
class VisualFailure:
  suite: str
  context: str
  errors: tuple[str, ...]
  screenshots: tuple[str, ...]
  repro: str


@dataclasses.dataclass(frozen=True)
class VisualReportSummary:
  artifact_name: str
  total: int
  failed: int
  failures: tuple[VisualFailure, ...]


@dataclasses.dataclass(frozen=True)
class PlannedAction:
  kind: ActionKind
  issue_number: int | None = None
  title: str = ""
  body: str = ""
  labels: tuple[str, ...] = ()
  label_name: str = ""
  label_color: str = ""
  label_description: str = ""


@dataclasses.dataclass(frozen=True)
class ReconcileInput:
  run: WorkflowRun
  jobs: tuple[JobInfo, ...]
  artifacts: tuple[ArtifactInfo, ...]
  job_logs: Mapping[int, str]
  open_issues: tuple[IssueInfo, ...]
  issue_comments: Mapping[int, Sequence[IssueComment]]
  visual_reports: tuple[VisualReportSummary, ...] = ()
  extra_secrets: tuple[str, ...] = ()


@dataclasses.dataclass(frozen=True)
class ReconcilePlan:
  actions: tuple[PlannedAction, ...]
  notes: tuple[str, ...] = ()
  skip_reason: str | None = None


@dataclasses.dataclass(frozen=True)
class _JobGroupContext:
  run: WorkflowRun
  workflow_slug: str
  job_slug: str
  jobs: tuple[JobInfo, ...]
  sibling_job_names: tuple[str, ...]
  artifacts: tuple[ArtifactInfo, ...]
  visual_reports: tuple[VisualReportSummary, ...]
  log_excerpt: str
  first_sha: str
  extra_secrets: tuple[str, ...]


class InputError(ValueError):
  """Raised when an event payload or CLI configuration is invalid."""


def _as_str(value: Any, default: str = "") -> str:
  return value if isinstance(value, str) else default


def _as_int(value: Any, field: str) -> int:
  if isinstance(value, bool) or not isinstance(value, int):
    raise InputError(
        f"expected integer for {field}, got {type(value).__name__}"
    )
  return value


def _require_non_empty_str(value: Any, field: str) -> str:
  if not isinstance(value, str) or not value.strip():
    raise InputError(f"expected non-empty string for {field}")
  return value.strip()


def slugify(text: str) -> str:
  """Converts a workflow or job name into a deterministic ASCII slug."""
  slug = _SLUG_NON_ALNUM_RE.sub("-", text.lower()).strip("-")
  slug = slug[:MAX_SLUG_CHARS].strip("-")
  return slug or "unknown"


def format_fingerprint(workflow_slug: str, job_slug: str) -> str:
  return f"<!-- imp-ci-failure:v1 workflow={workflow_slug} job={job_slug} -->"


def parse_fingerprint(body: str) -> tuple[str, str] | None:
  match = _FINGERPRINT_RE.search(body)
  if match is None:
    return None
  return match.group(1), match.group(2)


def format_sha_marker(head_sha: str) -> str:
  return f"<!-- imp-ci-failure-sha:{head_sha.lower()} -->"


def format_recovery_comment(run: WorkflowRun) -> str:
  return f"Fixed in {run.head_sha} — green run {run.html_url}"


def parse_workflow_run(
    payload: Mapping[str, Any], repo_override: str = ""
) -> WorkflowRun:
  """Parses a workflow_run webhook event or bare workflow_run API object."""
  raw_run = payload.get("workflow_run", payload)
  if not isinstance(raw_run, Mapping):
    raise InputError("workflow_run payload must be a JSON object")

  repo = repo_override.strip()
  if not repo:
    for container in (raw_run.get("repository"), payload.get("repository")):
      if isinstance(container, Mapping):
        candidate = _as_str(container.get("full_name")).strip()
        if candidate:
          repo = candidate
          break
  if not _REPO_RE.match(repo):
    raise InputError(f"invalid repository full name: {repo!r}")

  head_repo = ""
  raw_head_repo = raw_run.get("head_repository")
  if isinstance(raw_head_repo, Mapping):
    head_repo = _as_str(raw_head_repo.get("full_name")).strip()

  head_sha = _require_non_empty_str(raw_run.get("head_sha"), "head_sha").lower()
  if not _SHA_RE.match(head_sha):
    raise InputError(f"invalid head_sha: {head_sha!r}")

  run_id = _as_int(raw_run.get("id"), "workflow_run.id")
  name = _require_non_empty_str(raw_run.get("name"), "workflow_run.name")
  html_url = _as_str(raw_run.get("html_url")).strip()
  if not html_url:
    html_url = f"https://github.com/{repo}/actions/runs/{run_id}"
  raw_attempt = raw_run.get("run_attempt", 1)
  run_attempt = (
      raw_attempt if isinstance(raw_attempt, int) and raw_attempt > 0 else 1
  )

  return WorkflowRun(
      id=run_id,
      name=name,
      head_sha=head_sha,
      head_branch=_as_str(raw_run.get("head_branch")).strip(),
      html_url=html_url.rstrip("/"),
      conclusion=_as_str(raw_run.get("conclusion")).strip().lower(),
      event=_as_str(raw_run.get("event")).strip().lower(),
      repository=repo,
      head_repository=head_repo,
      run_started_at=_as_str(raw_run.get("run_started_at")).strip(),
      updated_at=_as_str(raw_run.get("updated_at")).strip(),
      run_attempt=run_attempt,
  )


def parse_jobs(raw_jobs: Sequence[Mapping[str, Any]]) -> tuple[JobInfo, ...]:
  """Parses GitHub Actions jobs JSON objects into typed JobInfo records."""
  jobs: list[JobInfo] = []
  for item in raw_jobs:
    if not isinstance(item, Mapping):
      continue
    steps: list[StepInfo] = []
    raw_steps = item.get("steps")
    if isinstance(raw_steps, Sequence) and not isinstance(raw_steps, str):
      for idx, st in enumerate(raw_steps, start=1):
        if not isinstance(st, Mapping):
          continue
        num = st.get("number")
        steps.append(
            StepInfo(
                number=num if isinstance(num, int) else idx,
                name=_as_str(st.get("name"), f"step {idx}").strip(),
                conclusion=_as_str(st.get("conclusion")).strip().lower(),
                started_at=_as_str(st.get("started_at")).strip(),
                completed_at=_as_str(st.get("completed_at")).strip(),
            )
        )
    jobs.append(
        JobInfo(
            id=_as_int(item.get("id"), "job.id"),
            name=_as_str(item.get("name"), "unknown").strip() or "unknown",
            conclusion=_as_str(item.get("conclusion")).strip().lower(),
            html_url=_as_str(item.get("html_url")).strip(),
            started_at=_as_str(item.get("started_at")).strip(),
            completed_at=_as_str(item.get("completed_at")).strip(),
            steps=tuple(steps),
        )
    )
  return tuple(jobs)


def parse_artifacts(
    raw_artifacts: Sequence[Mapping[str, Any]],
) -> tuple[ArtifactInfo, ...]:
  """Parses GitHub Actions artifact JSON objects into typed records."""
  artifacts: list[ArtifactInfo] = []
  for item in raw_artifacts:
    if not isinstance(item, Mapping):
      continue
    size = item.get("size_in_bytes", 0)
    artifacts.append(
        ArtifactInfo(
            id=_as_int(item.get("id"), "artifact.id"),
            name=_as_str(item.get("name"), "artifact").strip() or "artifact",
            size_in_bytes=size if isinstance(size, int) and size >= 0 else 0,
            expired=bool(item.get("expired", False)),
            archive_download_url=_as_str(
                item.get("archive_download_url")
            ).strip(),
        )
    )
  return tuple(artifacts)


def parse_issues(
    raw_issues: Sequence[Mapping[str, Any]],
) -> tuple[IssueInfo, ...]:
  """Parses open GitHub issues, excluding pull requests."""
  issues: list[IssueInfo] = []
  for item in raw_issues:
    if not isinstance(item, Mapping) or "pull_request" in item:
      continue
    labels: list[str] = []
    raw_labels = item.get("labels")
    if isinstance(raw_labels, Sequence) and not isinstance(raw_labels, str):
      for lbl in raw_labels:
        if isinstance(lbl, Mapping):
          nm = _as_str(lbl.get("name")).strip()
          if nm:
            labels.append(nm)
        elif isinstance(lbl, str) and lbl.strip():
          labels.append(lbl.strip())
    issues.append(
        IssueInfo(
            number=_as_int(item.get("number"), "issue.number"),
            title=_as_str(item.get("title")),
            body=_as_str(item.get("body")),
            html_url=_as_str(item.get("html_url")),
            labels=tuple(labels),
        )
    )
  return tuple(issues)


def parse_comments(
    raw_comments: Sequence[Mapping[str, Any]],
) -> tuple[IssueComment, ...]:
  """Parses GitHub issue comment JSON objects into typed records."""
  comments: list[IssueComment] = []
  for item in raw_comments:
    if not isinstance(item, Mapping):
      continue
    comments.append(
        IssueComment(
            id=_as_int(item.get("id"), "comment.id"),
            body=_as_str(item.get("body")),
        )
    )
  return tuple(comments)


def evaluate_skip_reason(run: WorkflowRun) -> str | None:
  """Returns a human-readable skip reason when a run must be ignored."""
  if run.name not in SUPPORTED_WORKFLOWS:
    return f"unsupported workflow {run.name!r}"
  if run.head_branch != TARGET_BRANCH:
    return f"non-{TARGET_BRANCH} branch {run.head_branch!r}"
  if run.event in IGNORED_EVENTS:
    return f"ignored event {run.event!r}"
  if (
      run.head_repository
      and run.head_repository.lower() != run.repository.lower()
  ):
    return f"cross-repository run from {run.head_repository!r}"
  if run.conclusion not in HANDLED_RUN_CONCLUSIONS:
    return f"ignored conclusion {run.conclusion!r}"
  return None


def strip_ansi(text: str) -> str:
  cleaned = text.lstrip("\ufeff").replace("\r\n", "\n").replace("\r", "\n")
  cleaned = _ANSI_RE.sub("", cleaned)
  return _CTRL_RE.sub("", cleaned)


def redact_secrets(text: str, extra_secrets: Sequence[str] = ()) -> str:
  """Strips ANSI codes, redacts secrets, and neutralizes marker spoofing."""
  out = strip_ansi(text)
  for secret in extra_secrets:
    if secret and len(secret) >= 8:
      out = out.replace(secret, "[REDACTED]")
  for pattern, replacement in _SECRET_PATTERNS:
    out = pattern.sub(replacement, out)
  return _MARKER_SPOOF_RE.sub("<!- - imp-ci-failure", out)


def _sanitize_cell(text: str, extra_secrets: Sequence[str] = ()) -> str:
  cleaned = redact_secrets(text, extra_secrets)
  return cleaned.replace("\n", " ").replace("|", r"\|").strip()


def _parse_utc_second(ts: str) -> int | None:
  """Parses an ISO-8601 timestamp into whole UTC epoch seconds."""
  if not ts:
    return None
  norm = ts.strip()
  if norm.endswith("Z"):
    norm = norm[:-1] + "+00:00"
  try:
    dt = datetime.datetime.fromisoformat(norm)
  except ValueError:
    return None
  if dt.tzinfo is None:
    dt = dt.replace(tzinfo=datetime.timezone.utc)
  return int(dt.timestamp())


def _slice_step_lines(lines: Sequence[str], step: StepInfo | None) -> list[str]:
  """Slices timestamped GHA job log lines to the failing step window."""
  parsed: list[tuple[int | None, str]] = []
  last_sec: int | None = None
  for raw in lines:
    match = _GHA_TS_LINE_RE.match(raw)
    if match is not None:
      last_sec = _parse_utc_second(match.group(1) + "Z")
      parsed.append((last_sec, match.group(2)))
    else:
      parsed.append((last_sec, raw))

  if step is not None:
    start_sec = _parse_utc_second(step.started_at)
    end_sec = _parse_utc_second(step.completed_at)
    if start_sec is not None and end_sec is not None and start_sec <= end_sec:
      window: list[str] = []
      for sec, body in parsed:
        if sec is None or sec < start_sec or sec > end_sec:
          continue
        # Step timestamps have 1s resolution; stop before the next step or
        # post-job cleanup when it starts within the same completed_at second.
        if (
            sec == end_sec
            and end_sec > start_sec
            and (
                body.startswith("##[group]Run ") or body == "Post job cleanup."
            )
        ):
          break
        window.append(body)
        if sec == end_sec and body.startswith(
            "##[error]Process completed with exit code"
        ):
          break
      if window:
        return window

  return [body for _, body in parsed]


def _cap_line(line: str) -> str:
  if len(line) <= MAX_LINE_CHARS:
    return line
  return line[:MAX_LINE_CHARS] + "... [line truncated]"


def extract_log_excerpt(
    raw_log: str,
    failed_steps: Sequence[StepInfo],
    extra_secrets: Sequence[str] = (),
) -> str:
  """Extracts sanitized error lines plus the last ~80 lines of failing steps."""
  if not raw_log.strip():
    return "(no log output available)"

  sanitized = redact_secrets(raw_log, extra_secrets)
  all_lines = sanitized.splitlines()
  while all_lines and not all_lines[-1].strip():
    all_lines.pop()
  if not all_lines:
    return "(no log output available)"

  target_step = failed_steps[0] if failed_steps else None
  step_lines = [
      _cap_line(ln) for ln in _slice_step_lines(all_lines, target_step)
  ]
  while step_lines and not step_lines[-1].strip():
    step_lines.pop()
  if not step_lines:
    return "(no log output available)"

  if len(step_lines) <= MAX_TAIL_LINES:
    return "\n".join(step_lines)

  head = step_lines[:-MAX_TAIL_LINES]
  tail = step_lines[-MAX_TAIL_LINES:]
  error_hits = [
      ln
      for ln in head
      if _ERROR_LINE_RE.search(ln) and not _NON_ERROR_LINE_RE.search(ln)
  ]
  parts: list[str] = []
  if error_hits:
    shown = error_hits[-MAX_ERROR_LINES:]
    omitted_err = len(error_hits) - len(shown)
    header = f"--- earlier error lines ({len(shown)} of {len(error_hits)}) ---"
    if omitted_err == 0:
      header = f"--- earlier error lines ({len(shown)}) ---"
    parts.append(header)
    parts.extend(shown)
  parts.append(
      f"--- last {len(tail)} of {len(step_lines)} lines"
      f" ({len(head)} earlier lines omitted) ---"
  )
  parts.extend(tail)
  return "\n".join(parts)


def _fence_block(content: str, lang: str = "text") -> str:
  longest = max(
      (len(m.group(0)) for m in _BACKTICK_RUN_RE.finditer(content)), default=0
  )
  fence = "`" * max(3, longest + 1)
  return f"{fence}{lang}\n{content}\n{fence}"


def _extract_previous_log(body: str) -> str | None:
  """Extracts the delimited log tail from an existing auto-filed issue body."""
  start = body.find(LOG_BLOCK_START)
  if start < 0:
    return None
  end = body.find(LOG_BLOCK_END, start + len(LOG_BLOCK_START))
  if end < 0:
    return None
  inner = body[start + len(LOG_BLOCK_START) : end].strip("\n")
  lines = inner.splitlines()
  if (
      len(lines) >= 2
      and lines[0].startswith("```")
      and lines[-1].startswith("```")
  ):
    return "\n".join(lines[1:-1])
  return inner or None


def _build_log_diff(
    prev_log: str | None, new_log: str, prev_sha: str, new_sha: str
) -> str:
  """Formats a bounded unified diff between previous and current log tails."""
  if prev_log is None:
    return _fence_block(new_log, "text")
  prev_lines = prev_log.splitlines()
  new_lines = new_log.splitlines()
  if prev_lines == new_lines:
    return "_Log tail is unchanged from the previous failing run._"
  diff_lines = list(
      difflib.unified_diff(
          prev_lines,
          new_lines,
          fromfile=f"previous ({prev_sha[:10] or 'unknown'})",
          tofile=f"current ({new_sha[:10]})",
          lineterm="",
          n=2,
      )
  )
  if len(diff_lines) > MAX_DIFF_LINES:
    omitted = len(diff_lines) - MAX_DIFF_LINES
    diff_lines = diff_lines[:MAX_DIFF_LINES] + [
        f"... [{omitted} more diff lines truncated]"
    ]
  return _fence_block("\n".join(diff_lines), "diff")


def _format_bytes(size: int) -> str:
  if size >= 1024 * 1024:
    return f"{size / (1024 * 1024):.1f} MiB"
  if size >= 1024:
    return f"{size / 1024:.1f} KiB"
  return f"{size} B"


def _artifact_sort_key(artifact: ArtifactInfo) -> tuple[int, str]:
  lower = artifact.name.lower()
  is_diag = lower.startswith(_DIAGNOSTIC_ARTIFACT_PREFIXES)
  return (0 if is_diag else 1, lower)


def _render_artifacts_section(
    run: WorkflowRun,
    artifacts: Sequence[ArtifactInfo],
    extra_secrets: Sequence[str],
) -> str:
  """Renders direct artifact links and the gh run download command."""
  lines = ["## Diagnostic & Screenshot Artifacts", ""]
  if not artifacts:
    lines.append(
        f"No artifacts were uploaded for this run ([run page]({run.html_url}))."
    )
    return "\n".join(lines)

  ordered = sorted(artifacts, key=_artifact_sort_key)
  shown = ordered[:MAX_ARTIFACTS_LISTED]
  for art in shown:
    safe_name = _sanitize_cell(art.name, extra_secrets)
    url = f"{run.html_url}/artifacts/{art.id}"
    status = " (expired)" if art.expired else ""
    lines.append(
        f"- [`{safe_name}`]({url}) — {_format_bytes(art.size_in_bytes)}{status}"
    )
  if len(ordered) > len(shown):
    lines.append(
        f"- _...and {len(ordered) - len(shown)} more on"
        f" [the run artifacts page]({run.html_url}#artifacts)._"
    )
  lines.extend([
      "",
      "Download all artifacts locally:",
      "",
      _fence_block(
          f"gh run download {run.id} --repo {shlex.quote(run.repository)}"
          f" --dir /tmp/imp-run-{run.id}",
          "sh",
      ),
  ])
  return "\n".join(lines)


def _flatten_strings(value: Any, limit: int) -> tuple[str, ...]:
  """Normalizes a JSON scalar, mapping, or sequence into compact strings."""
  if isinstance(value, Mapping):
    return (json.dumps(value, sort_keys=True),) if value else ()
  if not isinstance(value, Sequence) or isinstance(value, str):
    if isinstance(value, str) and value.strip():
      return (value.strip(),)
    return ()
  out: list[str] = []
  for item in value:
    if len(out) >= limit:
      break
    if isinstance(item, str) and item.strip():
      out.append(item.strip())
    elif isinstance(item, Mapping):
      msg = (
          _as_str(item.get("message"))
          or _as_str(item.get("error"))
          or _as_str(item.get("assertion"))
          or _as_str(item.get("path"))
          or _as_str(item.get("file"))
          or json.dumps(item, sort_keys=True)
      )
      if msg.strip():
        out.append(msg.strip())
  return tuple(out)


def parse_visual_report_json(
    artifact_name: str, raw_bytes: bytes
) -> VisualReportSummary | None:
  """Parses a visual-report.json payload into a compact failure summary."""
  try:
    data = json.loads(raw_bytes.decode("utf-8", errors="replace"))
  except (json.JSONDecodeError, RecursionError):
    return None
  if not isinstance(data, Mapping):
    return None
  entries = data.get("suites")
  if not isinstance(entries, list):
    entries = data.get("results")
  if not isinstance(entries, list):
    return None

  total = 0
  failures: list[VisualFailure] = []
  for entry in entries:
    if not isinstance(entry, Mapping):
      continue
    total += 1
    status = _as_str(entry.get("status")).strip().lower()
    passed = entry.get("passed")
    ok = entry.get("ok")
    is_failed = (
        status in {"fail", "failed", "failure", "error", "timed_out"}
        or (isinstance(passed, bool) and not passed)
        or (isinstance(ok, bool) and not ok)
    )
    if not is_failed:
      continue
    suite = (
        _as_str(entry.get("name"))
        or _as_str(entry.get("suite"))
        or _as_str(entry.get("id"))
        or f"suite-{total}"
    ).strip()
    ctx_parts = [
        f"{key}={_as_str(entry.get(key)).strip()}"
        for key in ("view", "viewport", "theme")
        if _as_str(entry.get(key)).strip()
    ]
    raw_errors: list[str] = []
    for key in (
        "errors",
        "failures",
        "assertions",
        "console_errors",
        "geometry",
    ):
      raw_errors.extend(_flatten_strings(entry.get(key), 5))
    screenshots = _flatten_strings(entry.get("screenshots"), 6)
    repro = (
        _as_str(entry.get("repro_command"))
        or _as_str(entry.get("repro"))
        or _as_str(entry.get("command"))
    ).strip()
    failures.append(
        VisualFailure(
            suite=suite,
            context=", ".join(ctx_parts),
            errors=tuple(raw_errors[:5]),
            screenshots=screenshots,
            repro=repro,
        )
    )
  return VisualReportSummary(
      artifact_name=artifact_name,
      total=total,
      failed=len(failures),
      failures=tuple(failures[:MAX_VISUAL_FAILURES]),
  )


def extract_visual_report_from_zip(
    artifact_name: str, zip_bytes: bytes
) -> VisualReportSummary | None:
  """Safely extracts and parses visual-report.json from an artifact zip."""
  try:
    with zipfile.ZipFile(io.BytesIO(zip_bytes)) as zf:
      for info in zf.infolist():
        if info.is_dir():
          continue
        if pathlib.PurePosixPath(info.filename).name != "visual-report.json":
          continue
        if info.file_size > MAX_VISUAL_REPORT_BYTES:
          return None
        with zf.open(info, "r") as fh:
          raw = fh.read(MAX_VISUAL_REPORT_BYTES + 1)
        if len(raw) > MAX_VISUAL_REPORT_BYTES:
          return None
        return parse_visual_report_json(artifact_name, raw)
  except (
      zipfile.BadZipFile,
      zlib.error,
      EOFError,
      OSError,
      ValueError,
      RuntimeError,
  ):
    return None
  return None


def _select_visual_reports(
    job_slug: str, reports: Sequence[VisualReportSummary]
) -> tuple[VisualReportSummary, ...]:
  """Selects visual reports matching the failing job's platform."""
  if not reports:
    return ()
  for job_keys, art_keys in (
      (("ios", "simulator"), ("ios",)),
      (("server",), ("server",)),
      (("pwa",), ("pwa",)),
      (("web",), ("web", "pwa")),
  ):
    if any(k in job_slug for k in job_keys):
      return tuple(
          r
          for r in reports
          if any(k in r.artifact_name.lower() for k in art_keys)
      )
  return tuple(reports)


def _render_visual_reports_section(
    reports: Sequence[VisualReportSummary], extra_secrets: Sequence[str]
) -> str:
  """Renders failing suites, errors, screenshots, and repros from reports."""
  if not reports:
    return ""
  lines = ["## Visual Report Summary", ""]
  for rep in reports:
    art_name = _sanitize_cell(rep.artifact_name, extra_secrets)
    lines.append(
        f"From `{art_name}` (`visual-report.json`):"
        f" **{rep.failed}/{rep.total}** suite(s) failed."
    )
    for item in rep.failures:
      suite = _sanitize_cell(item.suite, extra_secrets)
      ctx = (
          f" ({_sanitize_cell(item.context, extra_secrets)})"
          if item.context
          else ""
      )
      lines.append(f"- **{suite}**{ctx}")
      for err in item.errors:
        lines.append(
            f"  - Error: `{_cap_line(_sanitize_cell(err, extra_secrets))}`"
        )
      if item.screenshots:
        shots = ", ".join(
            f"`{_sanitize_cell(s, extra_secrets)}`" for s in item.screenshots
        )
        lines.append(f"  - Screenshots: {shots}")
      if item.repro:
        lines.append(
            "  - Repro:"
            f" `{_cap_line(_sanitize_cell(item.repro, extra_secrets))}`"
        )
    lines.append("")
  return "\n".join(lines).rstrip()


def repro_commands_for(
    workflow_slug: str, job_slug: str, run: WorkflowRun
) -> tuple[str, ...]:
  """Maps a (workflow, job) slug pair to exact local reproduction commands."""
  for wf, needles, cmds in _REPRO_RULES:
    if wf == workflow_slug and any(n in job_slug for n in needles):
      return (f"git checkout {run.head_sha}", *cmds)
  return (
      f"git checkout {run.head_sha}",
      f"gh run view {run.id} --repo {shlex.quote(run.repository)} --log-failed",
      "./tools/verify/doctor.sh --strict && ./tools/verify/test.sh",
  )


def _enforce_body_cap(
    prefix: str, body_after_prefix: str, max_chars: int = MAX_BODY_CHARS
) -> str:
  full = prefix + body_after_prefix
  if len(full) <= max_chars:
    return full
  budget = max(0, max_chars - len(prefix) - len(TRUNCATION_NOTICE))
  return prefix + body_after_prefix[:budget] + TRUNCATION_NOTICE


def _fit_log_excerpt(
    render_fn: Any, log_excerpt: str, max_chars: int = MAX_BODY_CHARS
) -> str:
  """Trims earlier log lines so the rendered body stays in budget."""
  rendered = render_fn(log_excerpt)
  if len(rendered) <= max_chars:
    return rendered
  marker = "... [earlier log excerpt truncated to fit issue size limit]\n"
  overhead = len(render_fn(marker))
  budget = max(0, max_chars - overhead)
  trimmed = marker + log_excerpt[-budget:] if budget > 0 else marker.strip()
  candidate = render_fn(trimmed)
  if len(candidate) > max_chars and budget > 0:
    budget = max(0, budget - (len(candidate) - max_chars))
    trimmed = marker + log_excerpt[-budget:] if budget > 0 else marker.strip()
    candidate = render_fn(trimmed)
  return candidate


def _format_failed_steps(
    jobs: Sequence[JobInfo], extra_secrets: Sequence[str]
) -> str:
  names: list[str] = []
  for job in jobs:
    for st in job.failed_steps():
      label = _sanitize_cell(st.name, extra_secrets)
      if st.conclusion != "failure":
        label = f"{label} ({st.conclusion})"
      names.append(f"`{label}`")
  return ", ".join(names) if names else "_(no failing step reported)_"


def _format_job_links(
    jobs: Sequence[JobInfo], extra_secrets: Sequence[str]
) -> str:
  parts: list[str] = []
  for job in jobs:
    name = _sanitize_cell(job.name, extra_secrets)
    parts.append(f"[{name}]({job.html_url})" if job.html_url else name)
  return ", ".join(parts)


def _issue_title(workflow_name: str, job_name: str) -> str:
  title = f"[CI Failure] {workflow_name}: {job_name}"
  if len(title) <= MAX_TITLE_CHARS:
    return title
  return title[: MAX_TITLE_CHARS - 3] + "..."


def _render_issue_body(ctx: _JobGroupContext) -> str:
  """Renders the full agent-ready Markdown body for a failing job group."""
  run = ctx.run
  markers = (
      f"{format_fingerprint(ctx.workflow_slug, ctx.job_slug)}\n"
      f"{format_sha_marker(run.head_sha)}\n"
      f"<!-- imp-ci-failure-first-sha:{ctx.first_sha} -->\n"
      f"<!-- imp-ci-failure-run:{run.id} -->\n\n"
  )
  commit_url = f"https://github.com/{run.repository}/commit/{run.head_sha}"
  timestamp = run.updated_at or run.run_started_at or "unknown"
  table_rows = [
      "| Field | Value |",
      "| --- | --- |",
      f"| Workflow | {_sanitize_cell(run.name, ctx.extra_secrets)} |",
      f"| Failed Job(s) | {_format_job_links(ctx.jobs, ctx.extra_secrets)} |",
      (
          "| Failed Step(s) |"
          f" {_format_failed_steps(ctx.jobs, ctx.extra_secrets)} |"
      ),
      (
          f"| Commit SHA | [`{run.head_sha[:12]}`]({commit_url})"
          f" (`{run.head_sha}`) |"
      ),
      (
          f"| Run URL | [Run #{run.id} (attempt {run.run_attempt})]"
          f"({run.html_url}) |"
      ),
      f"| Timestamp | `{_sanitize_cell(timestamp, ctx.extra_secrets)}` |",
      f"| Event | `{_sanitize_cell(run.event, ctx.extra_secrets)}` |",
  ]
  if ctx.first_sha != run.head_sha:
    first_url = f"https://github.com/{run.repository}/commit/{ctx.first_sha}"
    table_rows.append(
        f"| First Seen SHA | [`{ctx.first_sha[:12]}`]({first_url}) |"
    )
  if ctx.sibling_job_names:
    siblings = ", ".join(
        f"`{_sanitize_cell(n, ctx.extra_secrets)}`"
        for n in ctx.sibling_job_names
    )
    table_rows.append(f"| Other Failed Jobs | {siblings} |")

  visual_section = _render_visual_reports_section(
      ctx.visual_reports, ctx.extra_secrets
  )
  artifacts_section = _render_artifacts_section(
      run, ctx.artifacts, ctx.extra_secrets
  )
  repro_block = _fence_block(
      "\n".join(repro_commands_for(ctx.workflow_slug, ctx.job_slug, run)), "sh"
  )
  checklist = "\n".join([
      "## Agent Triage Checklist",
      "",
      (
          f"- [ ] Check out `{run.head_sha}` and inspect `git show --stat"
          f" {run.head_sha}`."
      ),
      (
          "- [ ] Download diagnostic/screenshot artifacts (if any) and inspect"
          f" `visual-report.json` or full logs via `gh run view {run.id} --repo"
          f" {shlex.quote(run.repository)} --log-failed`."
      ),
      "- [ ] Reproduce the failure locally using the command above.",
      (
          "- [ ] Identify the root cause and add or update a targeted"
          " regression test."
      ),
      (
          "- [ ] Re-run the failing check and `./tools/verify/doctor.sh"
          " --strict` before landing."
      ),
  ])

  def _assemble(excerpt: str) -> str:
    sections = [
        "\n".join(table_rows),
        "\n".join([
            "## Failed Step Log Tail",
            "",
            LOG_BLOCK_START,
            _fence_block(excerpt, "text"),
            LOG_BLOCK_END,
        ]),
    ]
    if visual_section:
      sections.append(visual_section)
    sections.extend([
        artifacts_section,
        f"## Local Repro Command\n\n{repro_block}",
        checklist,
    ])
    return markers + "\n\n".join(sections) + "\n"

  fitted = _fit_log_excerpt(_assemble, ctx.log_excerpt)
  if len(fitted) <= MAX_BODY_CHARS:
    return fitted
  return _enforce_body_cap(markers, fitted[len(markers) :])


def _render_repeat_comment(
    ctx: _JobGroupContext, prev_log: str | None, prev_sha: str
) -> str:
  """Renders a repeat-failure comment with the new SHA, run, and log diff."""
  run = ctx.run
  marker = f"{format_sha_marker(run.head_sha)}\n\n"
  commit_url = f"https://github.com/{run.repository}/commit/{run.head_sha}"
  timestamp = run.updated_at or run.run_started_at or "unknown"
  diff_block = _build_log_diff(
      prev_log, ctx.log_excerpt, prev_sha, run.head_sha
  )
  artifacts_line = "- **Artifacts:** none"
  if ctx.artifacts:
    artifacts_line = (
        f"- **Artifacts:** {len(ctx.artifacts)} uploaded"
        f" (`gh run download {run.id} --repo {shlex.quote(run.repository)}`)"
    )
  header = "\n".join([
      (
          f"Still failing on [`{run.head_sha[:12]}`]({commit_url})"
          f" — [Run #{run.id} (attempt {run.run_attempt})]({run.html_url})"
      ),
      "",
      (
          "- **Failed Step(s):**"
          f" {_format_failed_steps(ctx.jobs, ctx.extra_secrets)}"
      ),
      (
          "- **Event / Timestamp:**"
          f" `{_sanitize_cell(run.event, ctx.extra_secrets)}` at"
          f" `{_sanitize_cell(timestamp, ctx.extra_secrets)}`"
      ),
      artifacts_line,
      "",
      "### Log Diff vs Previous Failure",
      "",
  ])
  return _enforce_body_cap(marker, header + diff_block + "\n")


def labels_for_workflow(workflow_slug: str) -> tuple[str, ...]:
  if workflow_slug == VISUAL_WORKFLOW_SLUG:
    return (LABEL_CI_FAILURE, LABEL_VISUAL_REGRESSION, LABEL_AGENT_TRIAGE)
  return (LABEL_CI_FAILURE, LABEL_AGENT_TRIAGE)


def _group_failed_jobs(
    jobs: Sequence[JobInfo], run: WorkflowRun
) -> list[tuple[str, tuple[JobInfo, ...]]]:
  """Groups failed jobs by slug, adding a fallback for workflow-level errors."""
  grouped: dict[str, list[JobInfo]] = {}
  for job in jobs:
    if job.conclusion in FAILED_JOB_CONCLUSIONS:
      grouped.setdefault(slugify(job.name), []).append(job)
  if not grouped:
    fallback = JobInfo(
        id=0,
        name="workflow",
        conclusion=run.conclusion,
        html_url=run.html_url,
        started_at=run.run_started_at,
        completed_at=run.updated_at,
        steps=(),
    )
    return [("workflow", (fallback,))]
  return [(slug, tuple(items)) for slug, items in grouped.items()]


def _combine_group_logs(
    jobs: Sequence[JobInfo],
    all_jobs: Sequence[JobInfo],
    job_logs: Mapping[int, str],
    extra_secrets: Sequence[str],
) -> str:
  """Builds a single sanitized log excerpt for one slug-grouped job set."""
  if len(jobs) == 1:
    job = jobs[0]
    raw = job_logs.get(job.id, "")
    if job.id == 0 and not raw and all_jobs:
      summary = [
          "No individual job reported failure, timed_out, or startup_failure.",
          "Reported job conclusions:",
      ]
      for item in all_jobs:
        name = _sanitize_cell(item.name, extra_secrets)
        conc = _sanitize_cell(item.conclusion or "unknown", extra_secrets)
        summary.append(f"- {name}: {conc} ({len(item.steps)} steps)")
      summary.append(
          "Inspect run annotations on the run page for runner-acquisition or"
          " workflow-level errors."
      )
      return "\n".join(summary)
    return extract_log_excerpt(raw, job.failed_steps(), extra_secrets)
  parts: list[str] = []
  for job in jobs:
    excerpt = extract_log_excerpt(
        job_logs.get(job.id, ""), job.failed_steps(), extra_secrets
    )
    parts.append(
        f"=== Job: {_sanitize_cell(job.name, extra_secrets)} ===\n{excerpt}"
    )
  return "\n\n".join(parts)


def _plan_failure(data: ReconcileInput) -> ReconcilePlan:
  """Plans label, create, comment, and update actions for a failed run."""
  run = data.run
  wf_slug = slugify(run.name)
  required_labels = labels_for_workflow(wf_slug)
  by_fp: dict[tuple[str, str], list[IssueInfo]] = {}
  for issue in data.open_issues:
    fp = parse_fingerprint(issue.body)
    if fp is not None:
      by_fp.setdefault(fp, []).append(issue)

  groups = _group_failed_jobs(data.jobs, run)
  all_failed_names: list[str] = []
  for _, grp in groups:
    all_failed_names.extend(j.name for j in grp)
  issue_actions: list[PlannedAction] = []
  notes: list[str] = []
  need_labels = False

  for job_slug, grp in groups:
    grp_names = {j.name for j in grp}
    siblings = tuple(n for n in all_failed_names if n not in grp_names)
    excerpt = _combine_group_logs(
        grp, data.jobs, data.job_logs, data.extra_secrets
    )
    reports = _select_visual_reports(job_slug, data.visual_reports)
    matches = sorted(by_fp.get((wf_slug, job_slug), ()), key=lambda i: i.number)

    if not matches:
      ctx = _JobGroupContext(
          run=run,
          workflow_slug=wf_slug,
          job_slug=job_slug,
          jobs=grp,
          sibling_job_names=siblings,
          artifacts=data.artifacts,
          visual_reports=reports,
          log_excerpt=excerpt,
          first_sha=run.head_sha,
          extra_secrets=data.extra_secrets,
      )
      issue_actions.append(
          PlannedAction(
              kind="create_issue",
              title=_issue_title(run.name, grp[0].name),
              body=_render_issue_body(ctx),
              labels=required_labels,
          )
      )
      need_labels = True
      continue

    existing = matches[0]
    comments = data.issue_comments.get(existing.number, ())
    latest_match = _SHA_MARKER_RE.search(existing.body)
    latest_sha = latest_match.group(1) if latest_match else ""
    first_match = _FIRST_SHA_MARKER_RE.search(existing.body)
    first_sha = (
        first_match.group(1) if first_match else (latest_sha or run.head_sha)
    )
    run_match = _RUN_MARKER_RE.search(existing.body)
    prev_run_id = int(run_match.group(1)) if run_match else 0
    comment_shas: set[str] = set()
    for comment in comments:
      for match in _SHA_MARKER_RE.finditer(comment.body):
        comment_shas.add(match.group(1))
    seen_shas = {s for s in (latest_sha, first_sha) if s} | comment_shas

    ctx = _JobGroupContext(
        run=run,
        workflow_slug=wf_slug,
        job_slug=job_slug,
        jobs=grp,
        sibling_job_names=siblings,
        artifacts=data.artifacts,
        visual_reports=reports,
        log_excerpt=excerpt,
        first_sha=first_sha,
        extra_secrets=data.extra_secrets,
    )
    if run.head_sha not in seen_shas:
      prev_log = _extract_previous_log(existing.body)
      issue_actions.append(
          PlannedAction(
              kind="comment_issue",
              issue_number=existing.number,
              body=_render_repeat_comment(ctx, prev_log, latest_sha),
          )
      )
    else:
      notes.append(
          f"issue #{existing.number} ({wf_slug}/{job_slug}):"
          f" SHA {run.head_sha[:12]} already recorded; skipping comment"
      )

    if run.head_sha != latest_sha and run.id >= prev_run_id:
      merged_labels = tuple(sorted(set(existing.labels) | set(required_labels)))
      issue_actions.append(
          PlannedAction(
              kind="update_issue",
              issue_number=existing.number,
              title=_issue_title(run.name, grp[0].name),
              body=_render_issue_body(ctx),
              labels=merged_labels,
          )
      )
      need_labels = True

  actions: list[PlannedAction] = []
  if need_labels:
    for name in required_labels:
      color, desc = LABEL_SPECS[name]
      actions.append(
          PlannedAction(
              kind="ensure_label",
              label_name=name,
              label_color=color,
              label_description=desc,
          )
      )
  actions.extend(issue_actions)
  return ReconcilePlan(actions=tuple(actions), notes=tuple(notes))


def _plan_success(data: ReconcileInput) -> ReconcilePlan:
  """Plans recovery comments and closures for a green workflow run."""
  run = data.run
  wf_slug = slugify(run.name)
  succeeded_slugs = {
      slugify(j.name) for j in data.jobs if j.conclusion == "success"
  }
  skipped_slugs = {
      slugify(j.name)
      for j in data.jobs
      if j.conclusion in SKIPPED_JOB_CONCLUSIONS
  } - succeeded_slugs

  recovery = format_recovery_comment(run)
  actions: list[PlannedAction] = []
  notes: list[str] = []
  for issue in sorted(data.open_issues, key=lambda i: i.number):
    fp = parse_fingerprint(issue.body)
    if fp is None or fp[0] != wf_slug:
      continue
    job_slug = fp[1]
    run_match = _RUN_MARKER_RE.search(issue.body)
    prev_run_id = int(run_match.group(1)) if run_match else 0
    if prev_run_id and run.id < prev_run_id:
      notes.append(
          f"keeping issue #{issue.number} open:"
          f" run {run.id} is older than failing run {prev_run_id}"
      )
      continue
    if job_slug in skipped_slugs:
      notes.append(
          f"keeping issue #{issue.number} open:"
          f" job {job_slug!r} was skipped in run {run.id}"
      )
      continue
    comments = data.issue_comments.get(issue.number, ())
    already_commented = any(recovery in c.body for c in comments)
    if not already_commented:
      actions.append(
          PlannedAction(
              kind="comment_issue",
              issue_number=issue.number,
              body=recovery,
          )
      )
    actions.append(PlannedAction(kind="close_issue", issue_number=issue.number))
  return ReconcilePlan(actions=tuple(actions), notes=tuple(notes))


def plan_reconciliation(data: ReconcileInput) -> ReconcilePlan:
  """Computes the exact idempotent GitHub actions for a workflow_run."""
  reason = evaluate_skip_reason(data.run)
  if reason is not None:
    return ReconcilePlan(actions=(), skip_reason=reason)
  if data.run.conclusion == "failure":
    return _plan_failure(data)
  return _plan_success(data)


class _StripAuthRedirectHandler(urllib.request.HTTPRedirectHandler):
  """Drops Authorization headers when redirecting to a different origin."""

  def redirect_request(self, req, fp, code, msg, headers, newurl):
    redirected = super().redirect_request(req, fp, code, msg, headers, newurl)
    if redirected is None:
      return None
    src = urllib.parse.urlsplit(req.full_url)
    dst = urllib.parse.urlsplit(redirected.full_url)
    if src.scheme == "https" and dst.scheme != "https":
      raise urllib.error.URLError("refusing HTTPS-to-HTTP redirect")
    if (src.scheme, src.netloc.lower()) != (dst.scheme, dst.netloc.lower()):
      for key in list(redirected.headers):
        if key.lower() == "authorization":
          del redirected.headers[key]
      for key in list(redirected.unredirected_hdrs):
        if key.lower() == "authorization":
          del redirected.unredirected_hdrs[key]
    return redirected


class GitHubClient:
  """Minimal GitHub REST API client backed by urllib.request."""

  def __init__(
      self,
      api_url: str,
      token: str,
      timeout: int = HTTP_TIMEOUT_SECONDS,
  ) -> None:
    parsed = urllib.parse.urlsplit(api_url.rstrip("/"))
    if parsed.scheme not in {"https", "http"} or not parsed.netloc:
      raise InputError(f"invalid GitHub API URL: {api_url!r}")
    if parsed.scheme == "http" and parsed.hostname not in {
        "127.0.0.1",
        "localhost",
        "::1",
    }:
      raise InputError(
          "plain http:// GitHub API URL is only allowed for loopback:"
          f" {api_url!r}"
      )
    self._api_url = api_url.rstrip("/")
    self._token = token
    self._timeout = timeout
    self._opener = urllib.request.build_opener(_StripAuthRedirectHandler())

  def _build_request(
      self,
      method: str,
      url: str,
      payload: Mapping[str, Any] | None = None,
      accept: str = "application/vnd.github+json",
  ) -> urllib.request.Request:
    """Constructs an authenticated GitHub REST API request."""
    data = json.dumps(payload).encode("utf-8") if payload is not None else None
    headers = {
        "Accept": accept,
        "Authorization": f"Bearer {self._token}",
        "User-Agent": "impromptu-ci-failure-filer/1",
        "X-GitHub-Api-Version": "2022-11-28",
    }
    if data is not None:
      headers["Content-Type"] = "application/json"
    return urllib.request.Request(
        url, data=data, headers=headers, method=method
    )

  def _open_with_retry(
      self, req: urllib.request.Request, idempotent: bool
  ) -> Any:
    """Opens a request, retrying transient failures only when idempotent."""
    attempts = 3 if idempotent else 1
    for attempt in range(attempts):
      try:
        return self._opener.open(req, timeout=self._timeout)
      except urllib.error.HTTPError as exc:
        if exc.code in {502, 503, 504} and attempt + 1 < attempts:
          time.sleep(0.5 * (attempt + 1))
          continue
        raise
      except urllib.error.URLError:
        if attempt + 1 < attempts:
          time.sleep(0.5 * (attempt + 1))
          continue
        raise
    raise RuntimeError("unreachable retry loop")

  def _request_json(
      self,
      method: str,
      path: str,
      payload: Mapping[str, Any] | None = None,
      idempotent: bool | None = None,
  ) -> Any:
    """Executes a JSON API request and decodes the response body."""
    url = f"{self._api_url}{path}"
    req = self._build_request(method, url, payload=payload)
    retry = method in {"GET", "PATCH"} if idempotent is None else idempotent
    with self._open_with_retry(req, idempotent=retry) as resp:
      raw = resp.read()
    return json.loads(raw.decode("utf-8")) if raw else None

  def _paginate(
      self, path: str, item_key: str | None = None
  ) -> list[Mapping[str, Any]]:
    """Collects paginated JSON mapping items up to MAX_PAGES."""
    sep = "&" if "?" in path else "?"
    items: list[Mapping[str, Any]] = []
    for page in range(1, MAX_PAGES + 1):
      data = self._request_json("GET", f"{path}{sep}per_page=100&page={page}")
      batch = (
          data.get(item_key, [])
          if item_key and isinstance(data, Mapping)
          else data
      )
      if not isinstance(batch, list) or not batch:
        break
      items.extend(x for x in batch if isinstance(x, Mapping))
      if len(batch) < 100:
        break
    return items

  def list_jobs(self, repo: str, run_id: int) -> tuple[JobInfo, ...]:
    raw = self._paginate(
        f"/repos/{repo}/actions/runs/{run_id}/jobs?filter=latest", "jobs"
    )
    return parse_jobs(raw)

  def list_artifacts(self, repo: str, run_id: int) -> tuple[ArtifactInfo, ...]:
    raw = self._paginate(
        f"/repos/{repo}/actions/runs/{run_id}/artifacts", "artifacts"
    )
    return parse_artifacts(raw)

  def list_open_issues(self, repo: str) -> tuple[IssueInfo, ...]:
    label = urllib.parse.quote(LABEL_CI_FAILURE, safe="")
    raw = self._paginate(f"/repos/{repo}/issues?state=open&labels={label}")
    return parse_issues(raw)

  def list_issue_comments(
      self, repo: str, issue_number: int
  ) -> tuple[IssueComment, ...]:
    raw = self._paginate(f"/repos/{repo}/issues/{issue_number}/comments")
    return parse_comments(raw)

  def fetch_job_log(self, repo: str, job_id: int) -> str:
    """Downloads a job log, keeping a bounded rolling tail on huge logs."""
    url = f"{self._api_url}/repos/{repo}/actions/jobs/{job_id}/logs"
    req = self._build_request("GET", url)
    try:
      with self._open_with_retry(req, idempotent=True) as resp:
        buf = bytearray()
        total = 0
        capped = False
        while True:
          chunk = resp.read(READ_CHUNK_BYTES)
          if not chunk:
            break
          total += len(chunk)
          buf.extend(chunk)
          if len(buf) > MAX_LOG_TAIL_BYTES:
            del buf[: len(buf) - MAX_LOG_TAIL_BYTES]
          if total >= MAX_LOG_STREAM_BYTES:
            capped = True
            break
    except urllib.error.HTTPError as exc:
      return f"(job log unavailable: HTTP {exc.code})"
    except (urllib.error.URLError, OSError) as exc:
      return f"(job log unavailable: {type(exc).__name__})"

    text = buf.decode("utf-8", errors="replace")
    if total > MAX_LOG_TAIL_BYTES and "\n" in text:
      text = text.split("\n", 1)[1]
    if capped:
      text += f"\n[log stream stopped after {MAX_LOG_STREAM_BYTES} bytes]"
    return text

  def fetch_visual_report(
      self, repo: str, artifact: ArtifactInfo
  ) -> VisualReportSummary | None:
    """Best-effort download of visual-report.json from a visual artifact zip."""
    if artifact.expired or artifact.size_in_bytes > MAX_VISUAL_ARTIFACT_BYTES:
      return None
    url = f"{self._api_url}/repos/{repo}/actions/artifacts/{artifact.id}/zip"
    req = self._build_request("GET", url)
    try:
      with self._open_with_retry(req, idempotent=True) as resp:
        raw = resp.read(MAX_VISUAL_ARTIFACT_BYTES + 1)
    except (urllib.error.HTTPError, urllib.error.URLError, OSError):
      return None
    if len(raw) > MAX_VISUAL_ARTIFACT_BYTES:
      return None
    return extract_visual_report_from_zip(artifact.name, raw)

  def apply_action(self, repo: str, action: PlannedAction) -> str:
    """Executes a single PlannedAction and returns a concise status line."""
    if action.kind == "ensure_label":
      try:
        self._request_json(
            "POST",
            f"/repos/{repo}/labels",
            payload={
                "name": action.label_name,
                "color": action.label_color,
                "description": action.label_description,
            },
            idempotent=True,
        )
        return f"created label {action.label_name!r}"
      except urllib.error.HTTPError as exc:
        if exc.code == 422:
          return f"label {action.label_name!r} already exists"
        raise
    if action.kind == "create_issue":
      created = self._request_json(
          "POST",
          f"/repos/{repo}/issues",
          payload={
              "title": action.title,
              "body": action.body,
              "labels": list(action.labels),
          },
      )
      num = created.get("number") if isinstance(created, Mapping) else "?"
      url = created.get("html_url", "") if isinstance(created, Mapping) else ""
      return f"created issue #{num} ({url}): {action.title}"
    if action.kind == "update_issue":
      self._request_json(
          "PATCH",
          f"/repos/{repo}/issues/{action.issue_number}",
          payload={
              "title": action.title,
              "body": action.body,
              "labels": list(action.labels),
          },
      )
      return f"updated issue #{action.issue_number}"
    if action.kind == "comment_issue":
      self._request_json(
          "POST",
          f"/repos/{repo}/issues/{action.issue_number}/comments",
          payload={"body": action.body},
      )
      return f"commented on issue #{action.issue_number}"
    if action.kind == "close_issue":
      self._request_json(
          "PATCH",
          f"/repos/{repo}/issues/{action.issue_number}",
          payload={"state": "closed", "state_reason": "completed"},
      )
      return f"closed issue #{action.issue_number}"
    raise ValueError(f"unknown action kind: {action.kind!r}")


def collect_and_plan(
    client: GitHubClient,
    run: WorkflowRun,
    extra_secrets: tuple[str, ...] = (),
) -> ReconcilePlan:
  """Fetches only the GitHub API state needed for run and builds a plan."""
  reason = evaluate_skip_reason(run)
  if reason is not None:
    return ReconcilePlan(actions=(), skip_reason=reason)

  wf_slug = slugify(run.name)
  open_issues = client.list_open_issues(run.repository)
  matching_issues = [
      issue
      for issue in open_issues
      if (fp := parse_fingerprint(issue.body)) is not None and fp[0] == wf_slug
  ]

  if run.conclusion == "success" and not matching_issues:
    return ReconcilePlan(
        actions=(),
        notes=(f"no open {wf_slug!r} failure issues to close",),
    )

  jobs = client.list_jobs(run.repository, run.id)
  comments: dict[int, tuple[IssueComment, ...]] = {
      issue.number: client.list_issue_comments(run.repository, issue.number)
      for issue in matching_issues
  }

  artifacts: tuple[ArtifactInfo, ...] = ()
  job_logs: dict[int, str] = {}
  visual_reports: list[VisualReportSummary] = []
  if run.conclusion == "failure":
    artifacts = client.list_artifacts(run.repository, run.id)
    for job in jobs:
      if job.conclusion in FAILED_JOB_CONCLUSIONS:
        job_logs[job.id] = client.fetch_job_log(run.repository, job.id)
    if wf_slug == VISUAL_WORKFLOW_SLUG:
      visual_arts = [a for a in artifacts if "visual" in a.name.lower()]
      for art in visual_arts[:MAX_VISUAL_ARTIFACTS]:
        report = client.fetch_visual_report(run.repository, art)
        if report is not None:
          visual_reports.append(report)

  return plan_reconciliation(
      ReconcileInput(
          run=run,
          jobs=jobs,
          artifacts=artifacts,
          job_logs=job_logs,
          open_issues=open_issues,
          issue_comments=comments,
          visual_reports=tuple(visual_reports),
          extra_secrets=extra_secrets,
      )
  )


def _format_dry_run_action(action: PlannedAction) -> str:
  """Formats a planned action for read-only --dry-run output."""
  if action.kind == "ensure_label":
    return f"[dry-run] ensure_label {action.label_name} (#{action.label_color})"
  if action.kind == "close_issue":
    return f"[dry-run] close_issue #{action.issue_number}"
  header = (
      f"[dry-run] {action.kind}"
      + (f" #{action.issue_number}" if action.issue_number is not None else "")
      + (f" title={action.title!r}" if action.title else "")
      + (f" labels={list(action.labels)}" if action.labels else "")
      + f" body_chars={len(action.body)}"
  )
  return f"{header}\n{action.body}"


def main(argv: Sequence[str] | None = None) -> int:
  parser = argparse.ArgumentParser(
      description="File, update, or close GitHub issues for CI workflow runs."
  )
  parser.add_argument(
      "--event-path",
      default=os.environ.get("GITHUB_EVENT_PATH", ""),
      help="Path to workflow_run JSON payload (default: $GITHUB_EVENT_PATH).",
  )
  parser.add_argument(
      "--repo",
      default=os.environ.get("GITHUB_REPOSITORY", ""),
      help="Repository owner/name (default: $GITHUB_REPOSITORY or payload).",
  )
  parser.add_argument(
      "--api-url",
      default=os.environ.get("GITHUB_API_URL", "https://api.github.com"),
      help="GitHub REST API base URL (default: $GITHUB_API_URL).",
  )
  parser.add_argument(
      "--dry-run",
      action="store_true",
      help="Fetch state and print planned actions without mutating GitHub.",
  )
  args = parser.parse_args(argv)

  if not args.event_path:
    print(
        "error: --event-path or GITHUB_EVENT_PATH is required", file=sys.stderr
    )
    return 2
  try:
    raw_text = pathlib.Path(args.event_path).read_text(encoding="utf-8")
    payload = json.loads(raw_text)
    if not isinstance(payload, Mapping):
      raise InputError("event JSON root must be an object")
    run = parse_workflow_run(payload, repo_override=args.repo)
  except (OSError, json.JSONDecodeError, InputError) as exc:
    print(f"error: failed to load workflow_run event: {exc}", file=sys.stderr)
    return 2

  skip_reason = evaluate_skip_reason(run)
  if skip_reason is not None:
    print(f"skipping run {run.id}: {skip_reason}")
    return 0

  token = os.environ.get("GITHUB_TOKEN", "").strip()
  if not token:
    print(
        "error: GITHUB_TOKEN environment variable is required", file=sys.stderr
    )
    return 2

  try:
    client = GitHubClient(args.api_url, token)
    plan = collect_and_plan(client, run, extra_secrets=(token,))
    for note in plan.notes:
      print(f"note: {note}")
    if not plan.actions:
      print(
          f"no actions required for run {run.id} ({run.name}: {run.conclusion})"
      )
      return 0
    for action in plan.actions:
      if args.dry_run:
        print(_format_dry_run_action(action))
      else:
        print(client.apply_action(run.repository, action))
  except InputError as exc:
    print(f"error: {exc}", file=sys.stderr)
    return 2
  except urllib.error.HTTPError as exc:
    detail = ""
    try:
      detail = redact_secrets(
          exc.read(512).decode("utf-8", errors="replace"), (token,)
      )
    except OSError:
      detail = ""
    safe_url = redact_secrets(str(exc.url), (token,))
    print(
        f"error: GitHub API HTTP {exc.code} on {safe_url}: {detail}",
        file=sys.stderr,
    )
    return 1
  except (urllib.error.URLError, OSError) as exc:
    print(
        "error: GitHub API request failed:"
        f" {redact_secrets(str(exc), (token,))}",
        file=sys.stderr,
    )
    return 1
  return 0


if __name__ == "__main__":
  sys.exit(main())
