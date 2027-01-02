#!/usr/bin/env python3
"""Fast (<2s) PWA-first layout lock and ImpHost contract parity test suite.

Verifies:
1. Zero non-test ``data-imp-host`` / ``dataset.impHost`` host-layout forks
   across ``clients/web/**`` and ``packages/*/ui/**`` (source and ``dist/``).
2. Zero non-test raw ``env(safe-area-inset-*)`` rules across
   ``packages/*/ui/**/*.{css,ts,js}`` (source and ``dist/``).
3. 1:1 Swift <-> TS <-> Rust ``ImpHost`` capability, protocol/version, and
   forbidden prototype/Tier-1 auth-key parity.
4. Negative synthetic fixtures proving every gate fails closed on drift, plus
   ``.github/workflows/ci.yml`` wiring for mobile CDP and ``push-relay`` checks.
"""

from __future__ import annotations

import importlib.util
import os
import pathlib
import shutil
import sys
import tempfile
from typing import Any
import unittest

SCRIPT_DIR = pathlib.Path(os.path.abspath(__file__)).parent
REPO_ROOT = SCRIPT_DIR.parent.parent


def _load_path_guards() -> Any:
  path = SCRIPT_DIR / "_path_guards.py"
  spec = importlib.util.spec_from_file_location(
      "_imp_platform_path_guards", str(path)
  )
  if spec is None or spec.loader is None:
    raise RuntimeError(f"failed to load {path}")
  mod = importlib.util.module_from_spec(spec)
  prev = sys.dont_write_bytecode
  sys.dont_write_bytecode = True
  try:
    spec.loader.exec_module(mod)
  finally:
    sys.dont_write_bytecode = prev
  return mod


PG = _load_path_guards()


def _write(path: pathlib.Path, content: str) -> None:
  path.parent.mkdir(parents=True, exist_ok=True)
  path.write_text(content, encoding="utf-8")


def _tmp_base() -> str:
  base = (
      os.environ.get("TEST_TMPDIR")
      or os.environ.get("TMPDIR")
      or tempfile.gettempdir()
  )
  os.makedirs(base, exist_ok=True)
  return base


class PlatformContractParityTest(unittest.TestCase):

  def setUp(self) -> None:
    super().setUp()
    self.tmp = pathlib.Path(
        tempfile.mkdtemp(prefix="platform_parity_", dir=_tmp_base())
    )

  def tearDown(self) -> None:
    shutil.rmtree(self.tmp, ignore_errors=True)
    super().tearDown()

  def _copy_contract_files(self) -> None:
    for rel in PG.IMP_HOST_CONTRACT_FILES:
      src = REPO_ROOT / rel
      dst = self.tmp / rel
      dst.parent.mkdir(parents=True, exist_ok=True)
      shutil.copyfile(src, dst)

  def _replace(self, rel: str, old: str, new: str) -> None:
    fp = self.tmp / rel
    text = fp.read_text(encoding="utf-8")
    self.assertIn(old, text, f"fixture anchor missing in {rel}")
    fp.write_text(text.replace(old, new, 1), encoding="utf-8")

  def test_repo_imp_host_contract_parity(self) -> None:
    findings = PG.scan_imp_host_contract_parity(REPO_ROOT, require_all=True)
    self.assertEqual(findings, [])

  def test_repo_pwa_layout_locks(self) -> None:
    findings, scanned = PG.scan_pwa_layout_locks(REPO_ROOT)
    self.assertEqual(findings, [])
    # Hermetic test runfiles stage only the 6 contract files; full checkouts
    # (and ci.yml audit / doctor.sh --strict) scan the entire UI tree.
    if (REPO_ROOT / "Cargo.toml").is_file():
      self.assertGreater(scanned, 100)

  def test_ci_workflow_wires_parity_cdp_and_push_relay(self) -> None:
    ci_text = (REPO_ROOT / ".github/workflows/ci.yml").read_text(
        encoding="utf-8"
    )
    for needle in (
        "tools/verify/platform_contract_parity_test.py",
        "packages/workbench/ui/tests/omnibox_keyboard_cdp.test.ts",
        "clients/mobile/tests/zone_a_viewport_cdp.test.ts",
        "IMP_REQUIRE_CDP=1",
        "cargo clippy --manifest-path clients/mobile/push-relay/Cargo.toml",
        "cargo test --manifest-path clients/mobile/push-relay/Cargo.toml",
    ):
      self.assertIn(needle, ci_text)
    # Cargo.lock is gitignored; push-relay CI commands must not pass --locked.
    for line in ci_text.splitlines():
      if "clients/mobile/push-relay/Cargo.toml" in line:
        self.assertNotIn("--locked", line)

  def test_rejects_data_imp_host_and_dataset_forks_in_src_and_dist(
      self,
  ) -> None:
    cases = (
        (
            "clients/web/theme/fork.css",
            "html[data-imp-host='ios'] .bar { opacity: 0.5; }\n",
            "data-imp-host",
        ),
        (
            "clients/web/dist/theme.css",
            "html[DATA-IMP-HOST=\"ios\"]{display:block}\n",
            "data-imp-host",
        ),
        (
            "packages/workbench/ui/shell.css",
            "html[data-imp-host-kb] { padding: 0; }\n",
            "data-imp-host",
        ),
        (
            "packages/flywheel/ui/view.ts",
            "const x = document.documentElement.dataset.impHost === 'ios';\n",
            "dataset.impHost",
        ),
        (
            "packages/flywheel/ui/dist/view.js",
            "const x=r.dataset?.['impHost']==='ios';\n",
            "dataset.impHost",
        ),
        (
            "clients/web/core/dist/app.js",
            "if(el.dataset?.impHost)return;\n",
            "dataset.impHost",
        ),
    )
    for rel, body, needle in cases:
      with self.subTest(rel=rel):
        fp = self.tmp / rel
        _write(fp, body)
        findings, _ = PG.scan_pwa_layout_locks(self.tmp)
        self.assertTrue(
            any(
                cat == PG.PLATFORM_PARITY_CAT
                and loc.startswith(f"{rel}:1")
                and needle in msg
                for cat, loc, msg in findings
            ),
            f"expected {needle} finding for {rel}, got {findings}",
        )
        fp.unlink()

  def test_rejects_raw_safe_area_inset_in_package_ui_only(self) -> None:
    # Canonical tokens.css and test files stay permitted.
    _write(
        self.tmp / "clients/web/theme/tokens.css",
        ":root { --imp-inset-top: env(safe-area-inset-top, 0px); }\n",
    )
    _write(
        self.tmp / "packages/flywheel/ui/tests/ok.test.ts",
        "// data-imp-host='ios' dataset.impHost env(safe-area-inset-top)\n",
    )
    _write(
        self.tmp / "packages/flywheel/ui/inline.test.ts",
        "const a = 'data-imp-host'; const b = 'env(safe-area-inset-left)';\n",
    )
    _write(
        self.tmp / "packages/flywheel/ui/ok.css",
        ".bar { padding-block-end: var(--imp-inset-bottom); }\n",
    )
    findings, scanned = PG.scan_pwa_layout_locks(self.tmp)
    self.assertEqual(findings, [])
    self.assertEqual(scanned, 2)

    for rel, body in (
        (
            "packages/flywheel/ui/bad.css",
            ".bar { padding-bottom: env(safe-area-inset-bottom, 0px); }\n",
        ),
        (
            "packages/flywheel/ui/bad.ts",
            "const css = 'padding-top: ENV( safe-area-inset-top )';\n",
        ),
        (
            "packages/flywheel/ui/dist/bad.js",
            "const s='padding-left:env(safe-area-inset-left)';\n",
        ),
    ):
      with self.subTest(rel=rel):
        fp = self.tmp / rel
        _write(fp, body)
        findings, _ = PG.scan_pwa_layout_locks(self.tmp)
        self.assertTrue(
            any(
                loc == f"{rel}:1" and "env(safe-area-inset-*)" in msg
                for _, loc, msg in findings
            ),
            f"expected safe-area finding for {rel}, got {findings}",
        )
        fp.unlink()

  def test_rejects_ios_supports_typography_forks(self) -> None:
    # Layout-only 100dvh guard, comments, and trailing rules pass.
    _write(
        self.tmp / "packages/workbench/ui/shell.css",
        (
            "@supports (-webkit-touch-callout: none) {\n"
            "  /* font-size: 16px stays forbidden */\n"
            "  html, body { block-size: 100%; min-block-size: 100dvh; }\n"
            "}\n"
            ".after { font-size: var(--imp-fs-base); }\n"
        ),
    )
    findings, _ = PG.scan_pwa_layout_locks(self.tmp)
    self.assertEqual(findings, [])

    cases = (
        (
            "clients/web/theme/base.css",
            (
                "@media (width <= 768px) {\n"
                "  @supports (-webkit-touch-callout: none) {\n"
                "    input { font-size: max(1rem, var(--imp-fs-md)); }\n"
                "  }\n"
                "}\n"
            ),
            3,
            "`font-size`",
        ),
        (
            "clients/web/dist/boot.css",
            (
                "@supports (-webkit-touch-callout:none){"
                ".a::before{content:'}'}"
                ".imp-omnibox-input{font-size:16px}}\n"
            ),
            1,
            "`font-size`",
        ),
        (
            "packages/workbench/ui/bad.ts",
            (
                "const css = `@supports (-webkit-touch-callout: none) {"
                " textarea { line-height: 1.8; } }`;\n"
            ),
            1,
            "`line-height`",
        ),
        (
            "packages/swarm/ui/bad.css",
            (
                "@supports (-webkit-touch-callout: none) {\n"
                "  :root { --imp-text-scale: 1.2; }\n"
                "}\n"
            ),
            2,
            "`--imp-text-scale`",
        ),
        (
            "clients/web/gallery/bad.html",
            (
                "<style>@supports (-webkit-touch-callout: none) {"
                " input { font: 16px monospace; } }</style>\n"
            ),
            1,
            "`font`",
        ),
    )
    for rel, body, line, prop in cases:
      with self.subTest(rel=rel):
        fp = self.tmp / rel
        _write(fp, body)
        findings, _ = PG.scan_pwa_layout_locks(self.tmp)
        self.assertTrue(
            any(
                cat == PG.PLATFORM_PARITY_CAT
                and loc == f"{rel}:{line}"
                and prop in msg
                and "-webkit-touch-callout" in msg
                for cat, loc, msg in findings
            ),
            f"expected {prop} finding at {rel}:{line}, got {findings}",
        )
        fp.unlink()

  def test_empty_fixture_skips_unless_require_all(self) -> None:
    self.assertEqual(
        PG.scan_imp_host_contract_parity(self.tmp, require_all=False), []
    )
    missing = PG.scan_imp_host_contract_parity(self.tmp, require_all=True)
    self.assertEqual(len(missing), len(PG.IMP_HOST_CONTRACT_FILES))

  def test_rejects_mismatched_capabilities_and_protocol(self) -> None:
    constants = "clients/mobile/ios/Sources/ImpromptuIOSCore/Constants.swift"
    bridge = "clients/mobile/ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift"
    platform = "clients/web/core/host/platform.ts"
    push = "packages/workbench/ui/push_client.ts"
    registry = "clients/mobile/src/registry.ts"

    mutations = (
        (
            "swift_extra_cap",
            constants,
            '"switcher.v1",\n    ]',
            '"switcher.v1",\n        "share.out_v1",\n    ]',
            "share.out_v1",
        ),
        (
            "swift_demo_outside_caps",
            constants,
            '"live_activity.v1",\n        "switcher.v1",\n    ]',
            (
                '"live_activity.v1",\n        "switcher.v1",\n'
                '        "demo.only_v1",\n    ]'
            ),
            "demo.only_v1",
        ),
        (
            "ts_type_missing_cap",
            platform,
            "  | 'constraints.v1'\n",
            "",
            "constraints.v1",
        ),
        (
            "ts_runtime_unknown_cap",
            platform,
            "has('constraints.v1')",
            "has('constraints.v1') && has('share.out_v1')",
            "share.out_v1",
        ),
        (
            "ts_runtime_retired_background_alias",
            platform,
            "has('background.delta_v1')",
            "has('background.delta_v1') || has('background.v1')",
            "background.v1",
        ),
        (
            "bridge_unknown_cap",
            bridge,
            "capSet.has('status_bar.v1')",
            "capSet.has('status_bar.v1') && capSet.has('rogue.v1')",
            "rogue.v1",
        ),
        (
            "bridge_missing_bootstrap_cap",
            bridge,
            "capSet.has('live_activity.v1')",
            "true",
            "live_activity.v1",
        ),
        (
            "push_client_unknown_cap",
            push,
            "platform.capabilities.has('push.relay_e2ee_v1')",
            "platform.capabilities.has('push.relay_v9')",
            "push.relay_v9",
        ),
        (
            "registry_unknown_relay_cap",
            registry,
            "handshake.capabilities.includes('push.relay_wake_v1')",
            "handshake.capabilities.includes('push.relay_v9')",
            "push.relay_v9",
        ),
        (
            "protocol_version_drift",
            constants,
            "impHostBridgeVersion = 1",
            "impHostBridgeVersion = 2",
            "protocol/version",
        ),
    )
    for name, rel, old, new, needle in mutations:
      with self.subTest(case=name):
        self._copy_contract_files()
        self._replace(rel, old, new)
        findings = PG.scan_imp_host_contract_parity(self.tmp, require_all=True)
        self.assertTrue(
            any(needle in msg for _, _, msg in findings),
            f"{name}: expected {needle!r} in {findings}",
        )

  def test_rejects_mismatched_forbidden_auth_keys_and_cookies(self) -> None:
    constants = "clients/mobile/ios/Sources/ImpromptuIOSCore/Constants.swift"
    bridge = "clients/mobile/ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift"
    platform = "clients/web/core/host/platform.ts"
    push = "packages/workbench/ui/push_client.ts"
    registry = "clients/mobile/src/registry.ts"
    auth = "state/http/src/auth.rs"

    mutations = (
        (
            "swift_missing_host_device",
            constants,
            '        "__Host-imp_ui_device",\n',
            "",
            "__Host-imp_ui_device",
        ),
        (
            "registry_missing_device",
            registry,
            "  'imp_ui_device',\n",
            "",
            "imp_ui_device",
        ),
        (
            "platform_missing_host_session",
            platform,
            " __Host-imp_ui_session",
            "",
            "__Host-imp_ui_session",
        ),
        (
            "push_missing_host_device",
            push,
            ", '__Host-imp_ui_device'",
            "",
            "__Host-imp_ui_device",
        ),
        (
            "bridge_proto_drift",
            bridge,
            (
                "const FORBIDDEN = new Set(['__proto__', 'constructor',"
                " 'prototype']);"
            ),
            "const FORBIDDEN = new Set(['__proto__', 'constructor']);",
            "prototype",
        ),
        (
            "new_rust_auth_cookie",
            auth,
            'pub const HOST_DEVICE_COOKIE_NAME: &str = "__Host-imp_ui_device";',
            (
                'pub const HOST_DEVICE_COOKIE_NAME: &str ='
                ' "__Host-imp_ui_device";\n'
                'pub const EXTRA_COOKIE_NAME: &str = "imp_ui_extra";'
            ),
            "imp_ui_extra",
        ),
    )
    for name, rel, old, new, needle in mutations:
      with self.subTest(case=name):
        self._copy_contract_files()
        self._replace(rel, old, new)
        findings = PG.scan_imp_host_contract_parity(self.tmp, require_all=True)
        self.assertTrue(
            any(needle in msg for _, _, msg in findings),
            f"{name}: expected {needle!r} in {findings}",
        )

  def test_ignores_commented_out_capability_and_detects_missing_peer(
      self,
  ) -> None:
    self._copy_contract_files()
    constants = "clients/mobile/ios/Sources/ImpromptuIOSCore/Constants.swift"
    self._replace(
        constants,
        '"switcher.v1",\n    ]',
        '"switcher.v1",\n        // "commented.v1",\n    ]',
    )
    self.assertEqual(
        PG.scan_imp_host_contract_parity(self.tmp, require_all=True), []
    )
    (self.tmp / "clients/mobile/src/registry.ts").unlink()
    findings = PG.scan_imp_host_contract_parity(self.tmp, require_all=False)
    self.assertTrue(
        any(
            loc == "clients/mobile/src/registry.ts" and "missing" in msg
            for _, loc, msg in findings
        ),
        findings,
    )

  def test_rejects_unapproved_ios_hooks_and_new_roots(self) -> None:
    cases = [
        (
            "agent/ui/agents.css",
            "html[data-imp-host='ios'] .x { padding: 0; }\n",
            "data-imp-host",
        ),
        (
            "clients/mobile/src/zone_a.css",
            ".x { padding-top: env(safe-area-inset-top, 0px); }\n",
            "env(safe-area-inset-*)",
        ),
        (
            "clients/mobile/src/app.ts",
            "const kb = el.getAttribute('data-imp-host-kb');\n",
            "data-imp-host",
        ),
        (
            "packages/demo/ui/a.css",
            ".x { font-size: max(1rem, var(--imp-fs-sm)); }\n",
            "max/clamp(1rem|16px)",
        ),
        (
            "packages/demo/ui/b.css",
            "[data-imp-glass] { background: var(--imp-surface-1); }\n",
            "legacy WebKit/glass/viewport shim",
        ),
        (
            "packages/demo/ui/c.css",
            ".x { -webkit-touch-callout: none; }\n",
            "-webkit-touch-callout",
        ),
        (
            "packages/demo/ui/d.ts",
            "const ok = /iPhone|iPad/.test(navigator.userAgent);\n",
            "IOS_HOOK_ALLOWLIST",
        ),
        (
            "packages/demo/ui/e.ts",
            "const C = (window as any).webkitAudioContext;\n",
            "legacy WebKit/glass/viewport shim",
        ),
        (
            "packages/demo/ui/f.ts",
            "const m = 'width=device-width, maximum-scale=1';\n",
            "maximum-scale",
        ),
        (
            "packages/demo/ui/g.css",
            "@supports (-webkit-touch-callout: none) { .x { color: red; } }\n",
            "-webkit-touch-callout",
        ),
        (
            "packages/demo/ui/h.css",
            ".x { height: -webkit-fill-available; }\n",
            "legacy WebKit/glass/viewport shim",
        ),
        (
            "packages/demo/ui/i.ts",
            "const s = (navigator as any).standalone;\n",
            "standalone",
        ),
        (
            "packages/demo/ui/i2.css",
            "@media (display-mode: standalone) { .x { padding: 0; } }\n",
            "display-mode",
        ),
        (
            "packages/demo/ui/j.ts",
            "const h = (window as any).ImpHost;\n",
            "window.ImpHost",
        ),
        (
            "packages/demo/ui/k.ts",
            "const n = (window as any).ImpNativeIntake;\n",
            "ImpNativeIntake",
        ),
        (
            "packages/demo/ui/l.ts",
            "const m = (window as any).webkit.messageHandlers.foo;\n",
            "messageHandlers",
        ),
        (
            "packages/demo/ui/m.ts",
            "if (platform.kind === 'ios') {}\n",
            ".kind === 'ios'",
        ),
        (
            "packages/workbench/ui/shell.css",
            (
                "@supports (-webkit-touch-callout: none) {"
                " :root { --imp-font-sans: system-ui; } }\n"
            ),
            "--imp-font-sans",
        ),
        (
            "packages/workbench/ui/shell.css",
            (
                "@supports (-webkit-touch-callout: none) {"
                " :root { --imp-lh-base: 1.8; } }\n"
            ),
            "--imp-lh-base",
        ),
        (
            "packages/demo/ui/scroll.css",
            ".s { overflow-y: auto; -webkit-overflow-scrolling: touch; }\n",
            "legacy WebKit/glass/viewport shim",
        ),
        (
            "clients/web/dist/scroll.css",
            ".s{-webkit-overflow-scrolling:touch}\n",
            "legacy WebKit/glass/viewport shim",
        ),
        (
            "clients/web/dist/shell.html",
            (
                '<meta name="viewport" content="width=device-width,'
                ' viewport-fit=cover, interactive-widget=resizes-content">\n'
            ),
            "legacy WebKit/glass/viewport shim",
        ),
    ]
    for rel, body, needle in cases:
      with self.subTest(rel=rel), tempfile.TemporaryDirectory() as td:
        root = pathlib.Path(td)
        p = root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(body, encoding="utf-8")
        findings, _ = PG.scan_pwa_layout_locks(root)
        self.assertTrue(
            any(needle in msg for _, _, msg in findings),
            f"expected {needle!r} finding for {rel}, got {findings}",
        )

  def test_ios_hook_allowlist_has_no_stale_or_unjustified_entries(self) -> None:
    rules = {
        hook_id: (exts, pat)
        for hook_id, exts, pat, _, _ in PG._IOS_HOOK_RULES  # pylint: disable=protected-access
    }
    self.assertEqual(set(PG.IOS_HOOK_ALLOWLIST), set(rules))
    full_checkout = (REPO_ROOT / "Cargo.toml").is_file()
    for hook_id, entries in PG.IOS_HOOK_ALLOWLIST.items():
      exts, pat = rules[hook_id]
      for rel, reason in entries.items():
        self.assertTrue(reason.strip(), f"empty reason for {(hook_id, rel)}")
        path = REPO_ROOT / rel
        self.assertIn(path.suffix.lower(), exts, (hook_id, rel))
        if not path.is_file():
          # Hermetic test runfiles stage only the 6 contract files; full
          # checkouts verify every allowlisted path exists and still matches.
          self.assertFalse(
              full_checkout, f"stale IOS_HOOK_ALLOWLIST path: {rel}"
          )
          continue
        cleaned = PG._strip_hook_comments(  # pylint: disable=protected-access
            path.read_text(encoding="utf-8"), path.suffix.lower()
        )
        self.assertRegex(
            cleaned, pat, f"stale IOS_HOOK_ALLOWLIST entry: {(hook_id, rel)}"
        )

  def test_ios_purity_scans_mobile_src_imp_src_and_retired_swift_shims(
      self,
  ) -> None:
    cases = (
        (
            "clients/mobile/src/app.ts",
            "el.getAttribute('data-imp-host-kb');\n",
            "data-imp-host-kb",
        ),
        (
            "imp/src/ui_bridge.rs",
            'const M: &str = "interactive-widget=resizes-content";\n',
            "interactive-widget=resizes-content",
        ),
        (
            "clients/web/src/frame.rs",
            'const C: &str = "-webkit-overflow-scrolling:touch;";\n',
            "-webkit-overflow-scrolling",
        ),
        (
            "clients/mobile/ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift",
            "const captureEditableCaret = () => {};\n",
            "captureEditableCaret",
        ),
        (
            "clients/mobile/ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift",
            "window.SharedWorker = new Proxy(window.SharedWorker, {});\n",
            "window.SharedWorker",
        ),
    )
    for rel, body, needle in cases:
      with self.subTest(needle=needle), tempfile.TemporaryDirectory() as td:
        root = pathlib.Path(td)
        p = root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(body, encoding="utf-8")
        findings = PG.scan_ios_purity(root)
        self.assertTrue(
            any(needle in msg for _, _, msg in findings),
            f"expected ios-purity finding {needle!r} for {rel}, got {findings}",
        )


if __name__ == "__main__":
  unittest.main()
