// Headless Chrome CDP E2E suite for `plugins/agents/ui/` (`<imp-agents-view>`):
// - Light + Dark theme parity & 0px horizontal overflow at 1440x900 and 375x812 (0 console/CSP errors)
// - Agent Runtime & Model Picker + Setup Readiness Banner + 1-click CLI install + Write-Only Secret Vault
// - Inline Permissions / AskUserQuestion / MCP Elicitation reply flows
// - File-level Checkpoint file list & two-step Revert receipt
// - Unified `effective_bucket_key` Quota Pills with `reset_at_ms` countdown, auto-resume cancel & no-reset safety

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { type Server, type ServerResponse, createServer } from 'node:http';
import { dirname, extname, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..', '..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CAPTURE_DIR = process.env['IMP_AGENTS_CAPTURE_DIR'] ?? '';
const CHROME =
  [process.env['IMP_CHROME_BIN'], process.env['CHROME_BIN'], '/usr/bin/google-chrome', '/usr/bin/chromium'].find(
    (c): c is string => Boolean(c && existsSync(c)),
  ) ?? null;

const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
};

function resolveAsset(urlPath: string): string | null {
  const clean = urlPath.split('?')[0] ?? '/';
  if (clean === '/theme/boot.css') return resolve(REPO_ROOT, 'ui/dist/boot.css');
  if (clean === '/theme/theme.css') return resolve(REPO_ROOT, 'ui/dist/theme.css');
  if (clean.startsWith('/core/host/')) {
    return resolve(REPO_ROOT, 'ui/core/host/dist', `${clean.slice(11).replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/core/transports/')) {
    return resolve(REPO_ROOT, 'ui/core/transports/dist', `${clean.slice(17).replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/core/webmcp/')) {
    return resolve(REPO_ROOT, 'ui/core/webmcp/dist', `${clean.slice('/core/webmcp/'.length).replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/core/')) {
    return resolve(REPO_ROOT, 'ui/core/dist', `${clean.slice(6).replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/components/')) {
    const rest = clean.slice(12);
    return rest.endsWith('.css')
      ? resolve(REPO_ROOT, 'ui/components', rest)
      : resolve(REPO_ROOT, 'ui/components/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/theme/')) {
    const rest = clean.slice(7);
    return rest.endsWith('.css')
      ? resolve(REPO_ROOT, 'ui/theme', rest)
      : resolve(REPO_ROOT, 'ui/theme/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/agents/')) {
    const rest = clean.slice(8);
    return rest.endsWith('.css')
      ? resolve(REPO_ROOT, 'plugins/agents/ui', rest)
      : resolve(REPO_ROOT, 'plugins/agents/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  return null;
}

const HTML = `<!doctype html><html lang="en"><head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
<script type="importmap">{"imports":{"@imp/core/":"/core/","@imp/components/":"/components/","@imp/theme":"/theme/index.js","@imp/theme/":"/theme/"}}</script>
<link rel="stylesheet" href="/theme/boot.css" />
<link rel="stylesheet" href="/theme/theme.css" />
<link rel="stylesheet" href="/components/icon.css" />
<link rel="stylesheet" href="/components/badge.css" />
<link rel="stylesheet" href="/components/dialog.css" />
<link rel="stylesheet" href="/components/confirm_gate.css" />
<link rel="stylesheet" href="/components/select.css" />
<link rel="stylesheet" href="/components/toast.css" />
<link rel="stylesheet" href="/agents/agents.css" />
<style>html,body,#app{height:100%;width:100%;margin:0;padding:0;overflow:hidden;background:var(--imp-surface-2);}</style>
</head><body><div id="app"></div><script type="module">
import * as reactive from '/core/reactive.js';
import { createWidgetRegistry } from '/core/widgets.js';
import * as theme from '/theme/theme.js';
import * as agentsPlugin from '/agents/index.js';

const cspErrors = [];
window.addEventListener('securitypolicyviolation', (e) => {
  cspErrors.push(e.violatedDirective + ':' + e.blockedURI);
});
window.__setScheme = (scheme) => {
  theme.setUserPrefs(
    scheme === 'dark'
      ? { theme: 'default', colorScheme: 'dark' }
      : { theme: 'default', colorScheme: 'light' },
  );
};
window.__getCspErrors = () => cspErrors.slice();
window.__setScheme('light');

const syncSig = reactive.signal({ phase: 'live', state: 'live', lastSeq: 1, pendingOps: 0, storeId: 'default', lastError: null, authRequired: false });
const reg = createWidgetRegistry({
  state: { sync: syncSig },
  theme: reactive.signal({ id: 'default', scheme: 'light', contrast: 'normal', density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false }),
});
agentsPlugin.registerWidgets(reg);
const ac = new AbortController();
window.__agentsSync = syncSig;
window.__agentsAbort = () => ac.abort();
await reg.mount({
  kind: agentsPlugin.AGENTS_RUNTIMES_VIEW_ID,
  paneId: 'pane:runtimes',
  root: document.getElementById('app'),
  signal: ac.signal,
  params: {},
  manifest: agentsPlugin.AGENTS_RUNTIMES_CAPABILITIES,
});
window.__agentsMounted = true;
</script></body></html>`;

describe('agents.runtimes headless Chrome CDP suite', { skip: !CHROME && !REQUIRE_CDP }, () => {
  let server: Server | null = null;
  let chrome: ChildProcess | null = null;
  let ws: WebSocket | null = null;
  let origin = '';
  let userDataDir = '';
  let seq = 0;
  const pending = new Map<number, { res: (v: unknown) => void; rej: (e: Error) => void }>();
  const errors: string[] = [];

  // Stateful mock backend exercising every AC4 route and edge case.
  const secretWrites: Array<{ plugin: string; key: string; byteLen: number }> = [];
  const installCalls: Array<{ plugin: string; body: Record<string, unknown> }> = [];
  const interactionReplies: Array<{ id: string; decision: Record<string, unknown> }> = [];
  const revertCalls: Array<{ sessionId: string; checkpointId: string }> = [];
  const sseClients = new Set<ServerResponse>();
  let sessionsGetCount = 0;
  let getSecretAttempts = 0;
  let codexEnabled = false;
  let codexInstalled = false;
  let codexKeyPresent = false;
  let codexCliAuth = false;
  let codexMode: 'auto' | 'cli_login' | 'api_key' = 'auto';
  let codexShareable = false;
  let codexAuthSession: Record<string, unknown> | null = null;
  let codexNextAuthMode: 'insecure' | 'device' | 'immediate_ok' | 'wipe' = 'insecure';
  let codexVerifyMode: 'partial' | 'full' = 'partial';
  let acpDualFixture = false;
  let acpSharedKey = false;
  let settingsBaseHash = 'ag-bh-1';
  const authPosts: Array<Record<string, unknown>> = [];
  const authPollUrls: string[] = [];
  const authCancels: Array<Record<string, unknown>> = [];
  const verifyPosts: Array<Record<string, unknown>> = [];
  const settingsPatches: Array<Record<string, unknown>> = [];
  const secretDeletes: string[] = [];
  let nextPatchGate: ((body: Record<string, unknown>) => Promise<GateReply | null>) | null = null;
  let wakeActive = true;
  let revertedTo: string | null = null;
  let runtimesGetCount = 0;
  let turnPostCount = 0;
  type GateReply = { readonly status: number; readonly body: unknown } | { readonly drop: true };
  let nextToggleGate: ((body: Record<string, unknown>) => Promise<GateReply | null>) | null = null;
  let nextTurnGate: ((body: Record<string, unknown>) => Promise<GateReply>) | null = null;
  let nextWakeGate: (() => Promise<GateReply | null>) | null = null;

  const baseNow = () => Date.now();
  const buildCodexSetup = () => {
    const ready = codexKeyPresent || codexCliAuth;
    const eff = codexMode === 'cli_login'
      ? (codexCliAuth ? 'cli_login' : 'unconfigured')
      : codexMode === 'api_key'
        ? (codexKeyPresent ? 'api_key' : 'unconfigured')
        : codexKeyPresent ? 'api_key' : codexCliAuth ? 'cli_login' : 'unconfigured';
    return {
    plugin: 'codex',
    enabled: codexEnabled,
    has_setup: true,
    state: !codexInstalled ? 'needs_binary' : !ready ? 'needs_secret' : 'ready',
    badge: !codexInstalled ? 'Needs CLI' : !ready ? 'Needs API Key' : 'Ready',
    summary: !codexInstalled
      ? 'Codex CLI binary `codex` is not installed yet.'
      : !ready
        ? 'Add OPENAI_API_KEY in Secret Vault or sign in via `codex login`.'
        : 'OpenAI Codex CLI and Secret Vault key verified.',
    next_action: !codexInstalled
      ? 'Install `codex` with one click below or keep Codex disabled.'
      : !ready
        ? 'Save OPENAI_API_KEY (write-only) to enable API-key turns.'
        : undefined,
    binaries: [
      {
        name: 'OpenAI Codex CLI',
        binary: 'codex',
        optional: false,
        state: codexInstalled ? 'ready' : 'needs_binary',
        detected_version: codexInstalled ? '0.44.0' : undefined,
        min_version: '0.39.0',
        installed_by_imp: codexInstalled,
        docs_url: 'https://github.com/openai/codex',
        install_recipes: [
          {
            id: 'npm',
            label: 'Install codex',
            manager: 'npm',
            command: 'npm install -g @openai/codex',
            uses_shell: false,
            door: 'one_way',
            requires_bin: 'npm',
            prerequisite_present: true,
          },
        ],
      },
    ],
    auth: {
      label: 'Codex account',
      authenticated: codexCliAuth,
      satisfied_by_secret: codexKeyPresent,
      login_cmd: ['codex', 'login'],
      device_login_cmd: ['codex', 'login', '--device-auth'],
      logout_cmd: ['codex', 'logout'],
    },
    cli_access: {
      declared: true,
      authenticated: codexCliAuth,
      label: 'Codex account',
      login_cmd: ['codex', 'login'],
      device_login_cmd: ['codex', 'login', '--device-auth'],
      logout_cmd: ['codex', 'logout'],
      has_login: true,
      has_device_login: true,
      has_logout: true,
      device_auth_recommended: true,
    },
    api_access: {
      declared: true,
      configured: codexKeyPresent,
      configured_keys: codexKeyPresent ? ['OPENAI_API_KEY'] : [],
      backends: codexKeyPresent ? ['keychain'] : [],
      has_stored_key: codexKeyPresent,
      has_env_key: false,
    },
    both_configured: codexCliAuth && codexKeyPresent,
    credential_mode: codexMode,
    effective_access: eff,
    secrets: [
      {
        key: 'OPENAI_API_KEY',
        env_var: 'OPENAI_API_KEY',
        optional: false,
        present: codexKeyPresent,
        backend: codexKeyPresent ? 'keychain' : undefined,
        fingerprint: codexKeyPresent ? '9c4e21b8' : undefined,
        ...(!codexKeyPresent && codexShareable ? { grant_required: true, shareable_from: 'models' } : {}),
        description: 'Stored in OS keychain / AEAD vault; never returned to the browser.',
      },
    ],
    checked_at_ms: baseNow(),
  };
  };

  const buildClaudeSetup = () => ({
    plugin: 'claude',
    enabled: true,
    has_setup: true,
    state: 'ready',
    badge: 'Ready',
    summary: 'Claude Code CLI v2.1.14 signed in and ready.',
    binaries: [
      {
        name: 'Claude Code CLI',
        binary: 'claude',
        optional: false,
        state: 'ready',
        detected_version: '2.1.14',
      },
    ],
    auth: { label: 'Claude subscription', authenticated: true, satisfied_by_secret: false },
    secrets: [
      {
        key: 'ANTHROPIC_API_KEY',
        env_var: 'ANTHROPIC_API_KEY',
        optional: true,
        present: true,
        backend: 'keychain',
        fingerprint: '4f8a10e2',
      },
    ],
    checked_at_ms: baseNow(),
  });

  const buildAcpSetup = () => ({
    plugin: 'acp',
    enabled: false,
    has_setup: true,
    state: 'ready',
    badge: 'Ready',
    summary: 'Universal ACP runtime (agy, gemini, opencode, muse) — opt-in.',
    require_any_binary: true,
    binaries: acpDualFixture
      ? [
          { name: 'Gemini CLI', binary: 'gemini', optional: true, any_of: 'acp_cli', state: 'ready', detected_version: '0.9.2' },
          { name: 'OpenCode', binary: 'opencode', optional: true, any_of: 'acp_cli', state: 'needs_binary' },
        ]
      : [
          { name: 'Gemini CLI', binary: 'gemini', optional: true, any_of: 'acp_cli', state: 'ready', detected_version: '0.9.2' },
        ],
    ...(acpDualFixture ? {
      cli_access: {
        declared: true,
        authenticated: false,
        label: 'ACP preset CLI',
        help: 'Sign in with `gemini` or `opencode auth login`.',
      },
    } : {}),
    secrets: acpDualFixture ? [{
      key: 'ANTHROPIC_API_KEY',
      env_var: 'ANTHROPIC_API_KEY',
      optional: true,
      present: acpSharedKey,
      ...(acpSharedKey ? { backend: 'vault', fingerprint: 'aa22cc44' } : { grant_required: true, shareable_from: 'claude' }),
    }] : [],
    checked_at_ms: baseNow(),
  });

  let pendingInteractions: Array<Record<string, unknown>> = [
    {
      interaction_id: 'intr-perm-1',
      inbox_node_id: 'node-1',
      inbox_kind: 'agent_permission',
      session_id: 'sess-01',
      agent_id: 'claude',
      runtime_id: 'claude',
      turn_id: 'turn-2',
      timeout_ms: 300_000,
      created_at_ms: Date.now() - 12_000,
      request: {
        interaction_id: 'intr-perm-1',
        title: 'Apply database migration in plugins/agents',
        payload: {
          kind: 'permission',
          tool_name: 'Bash',
          door: 'one_way',
          scope: 'workspace:/repo/impromptu',
          reason: 'Writes schema checkpoint snapshot and runs cargo test.',
          input_preview: { command: 'cargo test -p impromptu_agents --test checkpoints' },
        },
      },
    },
    {
      interaction_id: 'intr-q-1',
      inbox_node_id: 'node-2',
      inbox_kind: 'agent_question',
      session_id: 'sess-01',
      agent_id: 'claude',
      runtime_id: 'claude',
      turn_id: 'turn-2',
      timeout_ms: 300_000,
      created_at_ms: Date.now() - 9_000,
      request: {
        interaction_id: 'intr-q-1',
        title: 'Choose checkpoint retention policy',
        payload: {
          kind: 'question',
          questions: [
            {
              id: 'policy',
              prompt: 'How should file checkpoints prune after session close?',
              options: [
                { id: 'keep_20', label: 'Keep last 20 turns' },
                { id: 'keep_all', label: 'Keep full session' },
              ],
            },
          ],
        },
      },
    },
    {
      interaction_id: 'intr-el-1',
      inbox_node_id: 'node-3',
      inbox_kind: 'agent_elicitation',
      session_id: 'sess-01',
      agent_id: 'claude',
      runtime_id: 'claude',
      turn_id: 'turn-2',
      timeout_ms: 300_000,
      created_at_ms: Date.now() - 5_000,
      request: {
        interaction_id: 'intr-el-1',
        title: 'Configure test run target',
        payload: {
          kind: 'elicitation',
          server_name: 'impromptu-tasks',
          message: 'Provide the verification package to attach to the checkpoint receipt.',
          mode: 'form',
          requested_schema: {
            type: 'object',
            required: ['package'],
            properties: {
              package: { type: 'string', title: 'Crate name', description: 'e.g. impromptu_agents' },
              strict: { type: 'boolean', title: 'Strict lint gate' },
            },
          },
        },
      },
    },
  ];

  const buildSessions = () => [
    {
      session_id: 'sess-01',
      agent_id: 'claude',
      runtime_id: 'claude',
      title: 'Refactor checkpoint revert flow',
      model: 'claude-sonnet-4-6',
      cwd: '/repo/impromptu',
      status: pendingInteractions.length > 0 ? 'waiting_interaction' : 'ready',
      active_turn_id: pendingInteractions.length > 0 ? 'turn-2' : undefined,
      turn_count: 2,
      reverted_to_checkpoint: revertedTo ?? undefined,
      checkpoints: [
        { checkpoint_id: 'cp-001', label: 'Before coordinator refactor', created_at_ms: baseNow() - 180_000 },
        { checkpoint_id: 'cp-002', label: 'Added quota wake dedupe', created_at_ms: baseNow() - 60_000 },
      ],
    },
    {
      session_id: 'sess-02',
      agent_id: 'claude-opus',
      runtime_id: 'claude',
      title: 'Audit MCP capability scopes',
      model: 'claude-opus-4-7',
      cwd: '/repo/impromptu',
      status: 'interrupted',
      turn_count: 4,
      checkpoints: [],
    },
  ];

  const buildWakes = () => {
    const resetAt = baseNow() + 14 * 60_000;
    return wakeActive
      ? [
          {
            trigger_id: 'trig-q-1',
            session_id: 'sess-02',
            agent_id: 'claude-opus',
            runtime_id: 'claude',
            effective_bucket_key: 'anthropic:subscription:acct_9f21a0',
            constraint_id: 'five_hour',
            reset_at_ms: resetAt,
            jitter_ms: 4_000,
            wake_at_ms: resetAt + 4_000,
            attempt: 1,
            attempts_used: 0,
            max_retries: 3,
            status: 'active',
          },
        ]
      : [];
  };

  const buildFileCheckpoints = () => [
    {
      checkpoint_id: 'cp-001',
      session_id: 'sess-01',
      turn_seq: 1,
      turn_id: 'turn-1',
      workspace_ref: '/repo/impromptu',
      label: 'Before coordinator refactor',
      files: [
        { path: 'plugins/agents/src/checkpoints.rs', existed: true, sha256: 'aa11', size_bytes: 14_200, executable: false },
        { path: 'plugins/agents/src/scratch_new.rs', existed: false, size_bytes: 0, executable: false },
      ],
      changes: [{ path: 'plugins/agents/src/checkpoints.rs', status: 'modified', additions: 12, deletions: 4 }],
      truncated: false,
      created_at_ms: Date.now() - 180_000,
    },
    {
      checkpoint_id: 'cp-002',
      session_id: 'sess-01',
      turn_seq: 2,
      turn_id: 'turn-2',
      workspace_ref: '/repo/impromptu',
      label: 'Added quota wake dedupe',
      files: [
        { path: 'plugins/agents/src/quota_wake.rs', existed: true, sha256: 'bb22', size_bytes: 9_840, executable: false },
      ],
      changes: [],
      truncated: false,
      superseded_by: revertedTo === 'cp-001' ? 'cp-001' : undefined,
      created_at_ms: Date.now() - 60_000,
    },
  ];

  const tape = [
    {
      seq: 1,
      session_id: 'sess-01',
      runtime_id: 'claude',
      origin: 'coordinator',
      turn_id: 'turn-1',
      ts_ms: Date.now() - 170_000,
      event: { kind: 'message_delta', role: 'assistant', delta: 'Captured pre-turn snapshot cp-001 across 2 tracked files and verified atomic rollback invariants.' },
    },
    {
      seq: 2,
      session_id: 'sess-01',
      runtime_id: 'claude',
      origin: 'claude',
      turn_id: 'turn-2',
      ts_ms: Date.now() - 40_000,
      event: { kind: 'tool_call', call_id: 'c1', tool_name: 'Edit plugins/agents/src/quota_wake.rs', phase: 'completed' },
    },
  ];

  const send = <T = Record<string, unknown>>(method: string, params?: Record<string, unknown>): Promise<T> =>
    new Promise((res, rej) => {
      const id = ++seq;
      pending.set(id, { res: res as (v: unknown) => void, rej });
      ws!.send(JSON.stringify({ id, method, params }));
    });

  const evalJs = async <T>(expression: string): Promise<T> => {
    const r = await send<{
      result: { value?: T };
      exceptionDetails?: { text?: string; exception?: { description?: string } };
    }>('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    if (r.exceptionDetails) {
      throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text ?? 'CDP eval error');
    }
    return r.result.value as T;
  };

  const waitFor = async (expr: string, label: string): Promise<void> => {
    for (let i = 0; i < 80; i += 1) {
      if (await evalJs<boolean>(expr)) return;
      await new Promise((r) => setTimeout(r, 35));
    }
    assert.fail(`timed out waiting for ${label} (errors: ${errors.join(' | ')})`);
  };

  const setViewport = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await send('Emulation.setDeviceMetricsOverride', {
      width,
      height,
      deviceScaleFactor: 2,
      mobile,
    });
    await new Promise((r) => setTimeout(r, 80));
  };

  const saveShot = async (name: string): Promise<void> => {
    if (!CAPTURE_DIR) return;
    mkdirSync(CAPTURE_DIR, { recursive: true });
    const { data } = await send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
    writeFileSync(resolve(CAPTURE_DIR, name), Buffer.from(data, 'base64'));
  };

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required for IMP_REQUIRE_CDP=1');
    const readJson = (req: import('node:http').IncomingMessage): Promise<Record<string, unknown>> =>
      new Promise((res, rej) => {
        let raw = '';
        req.on('data', (c: Buffer) => {
          raw += c.toString('utf8');
        });
        req.on('end', () => {
          try {
            res(raw.trim() ? (JSON.parse(raw) as Record<string, unknown>) : {});
          } catch (e) {
            rej(e);
          }
        });
      });

    server = createServer(async (req, res) => {
      const path = (req.url ?? '/').split('?')[0] ?? '/';
      const method = req.method ?? 'GET';
      const json = (code: number, body: unknown): void => {
        res.writeHead(code, { 'content-type': MIME['.json'], 'cache-control': 'no-store' });
        res.end(JSON.stringify(body));
      };

      if (path === '/') {
        res.writeHead(200, {
          'content-type': MIME['.html'],
          'content-security-policy':
            "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; connect-src 'self'; img-src 'self' data:;",
        });
        res.end(HTML);
        return;
      }
      if (path === '/api/agents/runtimes' && method === 'GET') {
        runtimesGetCount += 1;
        json(200, {
          ok: true,
          agents_plugin_running: true,
          contract_group: 'agent_runtimes',
          contract_group_title: 'Agent Runtimes',
          runtimes: [
            {
              runtime_id: 'acp',
              plugin_id: 'acp',
              display_name: 'Universal ACP',
              description: 'ACP v1 stdio peer agent runtime.',
              provider_family: 'acp',
              contract_version: 1,
              contract_group: 'agent_runtimes',
              contract_group_title: 'Agent Runtimes',
              enabled: false,
              registered: false,
              running: false,
              models: ['gemini-2.5-pro'],
              presets: ['agy', 'gemini', 'opencode', 'muse'],
              capabilities: { resume: true, fork: true, cancel: true, interactive_permissions: true },
              setup: buildAcpSetup(),
            },
            {
              runtime_id: 'claude',
              plugin_id: 'claude',
              display_name: 'Claude Code',
              description: 'Native Claude Code peer agent runtime.',
              provider_family: 'anthropic',
              runtime_version: '2.1.14',
              contract_version: 1,
              contract_group: 'agent_runtimes',
              contract_group_title: 'Agent Runtimes',
              enabled: true,
              registered: true,
              running: true,
              models: ['claude-sonnet-4-6', 'claude-opus-4-7'],
              presets: [],
              capabilities: {
                resume: true,
                fork: true,
                revert: true,
                steer: true,
                cancel: true,
                mcp_attach: true,
                interactive_permissions: true,
                interactive_questions: true,
                interactive_elicitation: true,
                live_usage: true,
                live_quota: true,
              },
              setup: buildClaudeSetup(),
            },
            {
              runtime_id: 'codex',
              plugin_id: 'codex',
              display_name: 'OpenAI Codex',
              description: 'OpenAI Codex app-server runtime.',
              provider_family: 'openai',
              contract_version: 1,
              contract_group: 'agent_runtimes',
              contract_group_title: 'Agent Runtimes',
              enabled: codexEnabled,
              registered: codexEnabled && codexInstalled,
              running: codexEnabled && codexInstalled,
              models: ['gpt-5-codex', 'o3'],
              presets: [],
              capabilities: { resume: true, fork: true, revert: true, steer: true, cancel: true, live_usage: true },
              setup: buildCodexSetup(),
            },
          ],
          profiles: [],
          warnings: [],
        });
        return;
      }
      if (path === '/api/plugins/setup' && method === 'GET') {
        json(200, { ok: true, plugins: [buildClaudeSetup(), buildCodexSetup(), buildAcpSetup()] });
        return;
      }
      if (path === '/api/plugins/codex/toggle' && method === 'POST') {
        const body = await readJson(req);
        if (nextToggleGate) {
          const gate = nextToggleGate;
          nextToggleGate = null;
          const reply = await gate(body);
          if (reply) {
            if ('drop' in reply) { res.destroy(); return; }
            json(reply.status, reply.body);
            return;
          }
        }
        codexEnabled = Boolean(body['enabled']);
        json(200, { ok: true, enabled: codexEnabled });
        return;
      }
      if (path === '/api/plugins/codex/setup/install' && method === 'POST') {
        const body = await readJson(req);
        installCalls.push({ plugin: 'codex', body });
        if (body['confirmed'] === true) codexInstalled = true;
        json(200, { ok: true, executed: true, command: 'npm install -g @openai/codex', report: buildCodexSetup() });
        return;
      }
      if (path === '/api/plugins/codex/secrets') {
        if (method === 'GET') {
          getSecretAttempts += 1;
          json(405, { ok: false, error: 'secrets are write-only' });
          return;
        }
        if (method === 'PUT') {
          const body = await readJson(req);
          const val = typeof body['value'] === 'string' ? body['value'] : '';
          secretWrites.push({ plugin: 'codex', key: String(body['key'] ?? ''), byteLen: val.length });
          codexKeyPresent = val.length > 0 || (body['grant_existing'] === true && body['confirmed'] === true);
          json(200, { ok: true, plugin: 'codex', key: body['key'], present: codexKeyPresent, fingerprint: '9c4e21b8', backend: 'keychain' });
          return;
        }
        if (method === 'DELETE') {
          secretDeletes.push(req.url ?? path);
          codexKeyPresent = false;
          json(200, { ok: true, plugin: 'codex', key: 'OPENAI_API_KEY', present: false });
          return;
        }
      }
      if (path === '/api/plugins/acp/secrets' && method === 'PUT') {
        const body = await readJson(req);
        if (body['grant_existing'] === true && body['confirmed'] === true) acpSharedKey = true;
        json(200, { ok: true, plugin: 'acp', key: body['key'], present: acpSharedKey, fingerprint: 'aa22cc44', backend: 'vault' });
        return;
      }
      if (path === '/api/plugins/codex/setup/auth') {
        if (method === 'POST') {
          const body = await readJson(req);
          authPosts.push(body);
          if (body['action'] === 'logout') {
            codexCliAuth = false;
            codexAuthSession = null;
            json(200, { ok: true, plugin: 'codex', message: 'Signed out of codex CLI.', setup: buildCodexSetup() });
            return;
          }
          if (codexNextAuthMode === 'immediate_ok') {
            codexCliAuth = true;
            codexAuthSession = null;
            json(200, { ok: true, plugin: 'codex', message: 'Signed in to codex CLI.', setup: buildCodexSetup() });
            return;
          }
          const isInsec = codexNextAuthMode === 'insecure';
          const code = isInsec ? 'AGBD-0001' : codexNextAuthMode === 'wipe' ? 'AGWP-9999' : 'AGCD-4321';
          codexAuthSession = {
            session_id: `ag-${code}`,
            plugin: 'codex',
            action: body['action'],
            effective_action: body['action'],
            state: 'awaiting_user',
            challenge: {
              verification_url: isInsec ? 'http://insecure.example.com/bad' : 'https://auth.example.com/device',
              user_code: code,
            },
            message: 'Complete login in browser.',
          };
          json(200, { ok: true, plugin: 'codex', session: codexAuthSession });
          return;
        }
        if (method === 'GET') {
          authPollUrls.push(req.url ?? path);
          const st = codexAuthSession?.['state'];
          const active = st === 'running' || st === 'awaiting_user';
          json(200, {
            ok: true,
            plugin: 'codex',
            ...(codexAuthSession ? { session: codexAuthSession } : {}),
            ...(!active ? { setup: buildCodexSetup() } : {}),
          });
          return;
        }
      }
      if (path === '/api/plugins/codex/setup/auth/cancel' && method === 'POST') {
        const body = await readJson(req);
        authCancels.push(body);
        codexAuthSession = null;
        json(200, { ok: true, plugin: 'codex', setup: buildCodexSetup() });
        return;
      }
      if (path === '/api/plugins/codex/setup/verify' && method === 'POST') {
        const body = await readJson(req);
        verifyPosts.push(body);
        const target = String(body['target'] ?? 'both');
        if (target === 'auth') {
          json(200, { ok: true, plugin: 'codex', status: 'verified', target, latency_ms: 10, message: 'CLI verified.', checks: [{ ok: true, status: 'verified', track: 'cli', latency_ms: 10, message: 'ok' }], setup: buildCodexSetup() });
          return;
        }
        if (target === 'secret') {
          json(200, { ok: true, plugin: 'codex', status: 'verified', target, latency_ms: 12, message: 'API verified.', checks: [{ ok: true, status: 'verified', track: 'api', secret_key: 'OPENAI_API_KEY', latency_ms: 12, message: 'ok' }], setup: buildCodexSetup() });
          return;
        }
        if (codexVerifyMode === 'partial') {
          json(200, {
            ok: false, plugin: 'codex', status: 'key_rejected', target, latency_ms: 25,
            message: 'CLI passed; API key rejected.',
            checks: [
              { ok: true, status: 'verified', track: 'cli', latency_ms: 9, message: 'ok' },
              { ok: false, status: 'key_rejected', track: 'api', secret_key: 'OPENAI_API_KEY', latency_ms: 16, message: '401' },
            ],
            setup: buildCodexSetup(),
          });
          return;
        }
        json(200, {
          ok: true, plugin: 'codex', status: 'verified', target, latency_ms: 20,
          message: 'Both tracks verified.',
          checks: [
            { ok: true, status: 'verified', track: 'cli', latency_ms: 8, message: 'ok' },
            { ok: true, status: 'verified', track: 'api', secret_key: 'OPENAI_API_KEY', latency_ms: 12, message: 'ok' },
          ],
          setup: buildCodexSetup(),
        });
        return;
      }
      if (path === '/api/settings') {
        if (method === 'GET') {
          json(200, { view: 'values', file: { baseHash: settingsBaseHash }, values: {} });
          return;
        }
        if (method === 'PATCH') {
          const body = await readJson(req);
          settingsPatches.push(body);
          if (nextPatchGate) {
            const g = nextPatchGate;
            nextPatchGate = null;
            const rep = await g(body);
            if (rep) {
              if ('drop' in rep) { res.destroy(); return; }
              json(rep.status, rep.body);
              return;
            }
          }
          const ops = Array.isArray(body['ops']) ? (body['ops'] as Array<Record<string, unknown>>) : [];
          for (const op of ops) {
            if (op['path'] === 'plugins.codex.credential_mode') {
              codexMode = op['value'] as 'auto' | 'cli_login' | 'api_key';
            }
          }
          settingsBaseHash = `ag-bh-${settingsPatches.length + 1}`;
          json(200, { ok: true, changedPaths: ['plugins.codex.credential_mode'] });
          return;
        }
      }
      if (path === '/api/agents/quota' && method === 'GET') {
        const now = baseNow();
        const resetAt = now + 14 * 60_000;
        json(200, {
          ok: true,
          now_ms: now,
          total_events: 9,
          billed_usd: 0.48,
          shadow_usd: 4.12,
          buckets: [
            {
              effective_bucket_key: 'anthropic:subscription:acct_9f21a0',
              is_subscription: true,
              event_count: 6,
              totals: { uncached_input_tokens: 34_000, cache_read_tokens: 210_000, output_tokens: 18_000 },
              billed_usd: 0,
              shadow_usd: 4.12,
            },
            {
              effective_bucket_key: 'openai:api_key:fp8_9c4e21b8',
              is_subscription: false,
              event_count: 2,
              totals: { uncached_input_tokens: 19_000, output_tokens: 6_200 },
              billed_usd: 0.48,
              shadow_usd: 0,
            },
            {
              effective_bucket_key: 'google:oauth:gemini_cli',
              is_subscription: true,
              event_count: 1,
              totals: { total_tokens: 8_400 },
              billed_usd: 0,
              shadow_usd: 0,
            },
          ],
          quota_profiles: [],
          quota_snapshots: [
            {
              id: 'qs-1',
              bucket_key: 'anthropic:subscription:acct_9f21a0',
              constraint_id: 'five_hour',
              ts_ms: now - 2_000,
              remaining_fraction: 0,
              reset_at_ms: resetAt,
              errors_429: 2,
            },
            {
              id: 'qs-2',
              bucket_key: 'openai:api_key:fp8_9c4e21b8',
              constraint_id: 'tpm',
              ts_ms: now - 1_000,
              remaining_fraction: 0.84,
              errors_429: 0,
            },
            {
              id: 'qs-3',
              bucket_key: 'google:oauth:gemini_cli',
              constraint_id: 'rpm',
              ts_ms: now - 1_000,
              errors_429: 1,
            },
          ],
          quota_wakes: buildWakes(),
          auto_resume_policy: {
            enabled: true,
            max_retries: 3,
            min_jitter_ms: 1_000,
            max_jitter_ms: 5_000,
            resume_prompt: 'Continue.',
          },
        });
        return;
      }
      if (path === '/api/agents/sessions' && method === 'GET') {
        sessionsGetCount += 1;
        json(200, {
          ok: true,
          sessions: buildSessions(),
          pending_interactions: pendingInteractions,
          quota_wakes: buildWakes(),
        });
        return;
      }
      if (path === '/api/agents/sessions/sess-01' && method === 'GET') {
        json(200, {
          ok: true,
          session: buildSessions()[0],
          file_checkpoints: buildFileCheckpoints(),
          pending_interactions: pendingInteractions,
          quota_wakes: [],
        });
        return;
      }
      if (path === '/api/agents/sessions/sess-02' && method === 'GET') {
        json(200, {
          ok: true,
          session: buildSessions()[1],
          file_checkpoints: [],
          pending_interactions: [],
          quota_wakes: buildWakes(),
        });
        return;
      }
      if (path.endsWith('/tape') && method === 'GET') {
        const isFirst = path.includes('/sess-01/');
        json(200, { ok: true, session_id: isFirst ? 'sess-01' : 'sess-02', events: isFirst ? tape : [], last_seq: isFirst ? 2 : 0 });
        return;
      }
      if (path.endsWith('/events') && method === 'GET') {
        res.writeHead(200, {
          'content-type': 'text/event-stream',
          'cache-control': 'no-store',
          connection: 'keep-alive',
        });
        res.write(': keepalive\n\n');
        sseClients.add(res);
        req.on('close', () => sseClients.delete(res));
        return;
      }
      if (path.startsWith('/api/agents/interactions/') && path.endsWith('/reply') && method === 'POST') {
        const id = decodeURIComponent(path.slice('/api/agents/interactions/'.length, -'/reply'.length));
        const decision = await readJson(req);
        interactionReplies.push({ id, decision });
        pendingInteractions = pendingInteractions.filter((x) => x['interaction_id'] !== id);
        json(200, { ok: true, interaction: { interaction_id: id } });
        return;
      }
      if (path === '/api/agents/sessions/sess-01/revert' && method === 'POST') {
        const body = await readJson(req);
        const cpId = String(body['checkpoint_id'] ?? '');
        revertCalls.push({ sessionId: 'sess-01', checkpointId: cpId });
        revertedTo = cpId;
        json(200, {
          ok: true,
          session: buildSessions()[0],
          checkpoint: { checkpoint_id: cpId, label: 'Before coordinator refactor' },
          file_revert: {
            session_id: 'sess-01',
            checkpoint_id: cpId,
            workspace_ref: '/repo/impromptu',
            restored_files: ['plugins/agents/src/checkpoints.rs'],
            deleted_files: ['plugins/agents/src/scratch_new.rs'],
            unchanged_files: [],
          },
        });
        return;
      }
      if (path === '/api/agents/sessions/sess-01/turn' && method === 'POST') {
        const body = await readJson(req);
        turnPostCount += 1;
        if (nextTurnGate) {
          const gate = nextTurnGate;
          nextTurnGate = null;
          const reply = await gate(body);
          if ('drop' in reply) {
            if (!nextTurnGate) nextTurnGate = () => Promise.resolve(reply);
            res.destroy();
            return;
          }
          json(reply.status, reply.body);
          return;
        }
        json(200, { ok: true, turn_id: `turn-${turnPostCount}` });
        return;
      }
      if (path === '/api/agents/sessions/sess-02/quota-wake/cancel' && method === 'POST') {
        if (nextWakeGate) {
          const gate = nextWakeGate;
          nextWakeGate = null;
          const reply = await gate();
          if (reply) {
            if ('drop' in reply) { res.destroy(); return; }
            json(reply.status, reply.body);
            return;
          }
        }
        wakeActive = false;
        json(200, { ok: true, session_id: 'sess-02', cancelled: 1 });
        return;
      }
      const fsPath = resolveAsset(path);
      if (!fsPath || !existsSync(fsPath)) {
        res.writeHead(404);
        res.end('not found');
        return;
      }
      res.writeHead(200, { 'content-type': MIME[extname(fsPath)] ?? 'application/octet-stream' });
      res.end(readFileSync(fsPath));
    });

    await new Promise<void>((res) => server!.listen(0, '127.0.0.1', () => res()));
    const addr = server.address();
    assert.ok(addr && typeof addr === 'object');
    origin = `http://127.0.0.1:${addr.port}`;
    const tmpRoot = process.env['SWARM_TMP_ROOT'] || '/tmp';
    mkdirSync(tmpRoot, { recursive: true });
    userDataDir = mkdtempSync(resolve(tmpRoot, 'agents-cdp-'));
    chrome = spawn(
      CHROME,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        '--no-first-run',
        '--no-default-browser-check',
        '--disable-extensions',
        '--disable-background-networking',
        '--remote-debugging-port=0',
        `--user-data-dir=${userDataDir}`,
        'about:blank',
      ],
      { stdio: ['ignore', 'pipe', 'pipe'] },
    );
    const port = await new Promise<number>((res, rej) => {
      const t = setTimeout(() => rej(new Error('Chrome DevTools timeout')), 30_000);
      let buf = '';
      chrome!.stderr?.on('data', (c: Buffer) => {
        buf += c.toString('utf8');
        const m = buf.match(/DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)\//);
        if (m) {
          clearTimeout(t);
          res(Number(m[1]));
        }
      });
    });
    const pages = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()) as Array<{
      type: string;
      webSocketDebuggerUrl: string;
    }>;
    const target = pages.find((p) => p.type === 'page') ?? pages[0];
    assert.ok(target);
    ws = new WebSocket(target.webSocketDebuggerUrl);
    await new Promise<void>((res, rej) => {
      ws!.addEventListener('open', () => res(), { once: true });
      ws!.addEventListener('error', (e) => rej(new Error(String(e))), { once: true });
    });
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as {
        id?: number;
        result?: unknown;
        error?: { message: string };
        method?: string;
        params?: Record<string, unknown>;
      };
      if (msg.id !== undefined) {
        const p = pending.get(msg.id);
        pending.delete(msg.id);
        if (msg.error) p?.rej(new Error(msg.error.message));
        else p?.res(msg.result);
      } else if (msg.method === 'Runtime.exceptionThrown') {
        errors.push(`exception: ${JSON.stringify(msg.params?.['exceptionDetails'])}`);
      } else if (msg.method === 'Runtime.consoleAPICalled' && msg.params?.['type'] === 'error') {
        errors.push(`console.error: ${JSON.stringify(msg.params?.['args'])}`);
      }
    });
    await send('Page.enable');
    await send('Runtime.enable');
  });

  after(async () => {
    ws?.close();
    if (chrome && chrome.exitCode === null) {
      const exited = new Promise<void>((res) => chrome!.once('exit', () => res()));
      chrome.kill('SIGKILL');
      await exited;
    }
    if (server) {
      server.closeAllConnections?.();
      server.close();
    }
    if (userDataDir) rmSync(userDataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  });

  it('passes Light + Dark 1440x900 & 375x812 0px-overflow and exercises setup/secrets, approvals, checkpoints & quota wakes', async () => {
    const assertZeroOverflow = async (label: string): Promise<string> => {
      const metrics = await evalJs<{
        docOverflow: number;
        scrollOverflow: number;
        maxChildOverflow: number;
        bg: string;
        csp: string[];
      }>(`(() => {
        const de = document.documentElement;
        const sc = document.querySelector('.ag-scroll');
        const view = document.querySelector('imp-agents-view');
        const vw = de.clientWidth;
        let maxChild = 0;
        for (const el of document.querySelectorAll('imp-agents-view *')) {
          const r = el.getBoundingClientRect();
          if (r.width > 0 && r.right - vw > maxChild) maxChild = Math.round(r.right - vw);
        }
        return {
          docOverflow: de.scrollWidth - de.clientWidth,
          scrollOverflow: sc ? sc.scrollWidth - sc.clientWidth : 0,
          maxChildOverflow: maxChild,
          bg: view ? getComputedStyle(view).backgroundColor : '',
          csp: window.__getCspErrors(),
        };
      })()`);
      assert.equal(metrics.docOverflow, 0, `${label}: document horizontal overflow must be 0px`);
      assert.equal(metrics.scrollOverflow, 0, `${label}: .ag-scroll horizontal overflow must be 0px`);
      assert.ok(metrics.maxChildOverflow <= 0, `${label}: child overflow ${metrics.maxChildOverflow}px > 0px`);
      assert.deepEqual(metrics.csp, [], `${label}: zero CSP violations`);
      return metrics.bg;
    };

    await setViewport(1440, 900, false);
    await send('Page.navigate', { url: origin });
    await waitFor(
      "Boolean(window.__agentsMounted && document.querySelectorAll('[data-testid=\"quota-pill\"]').length === 3)",
      'agents view initial hydration',
    );

    // 1. Light + Dark parity and 0px horizontal overflow at 1440x900 and 375x812.
    const lightBg = await assertZeroOverflow('desktop-light-1440x900');
    await saveShot('agents_desktop_light_1440x900.png');

    await evalJs("window.__setScheme('dark')");
    await new Promise((r) => setTimeout(r, 60));
    const darkBg = await assertZeroOverflow('desktop-dark-1440x900');
    assert.notEqual(lightBg, darkBg, 'Light and Dark themes must resolve distinct --imp-* surface tokens');
    await saveShot('agents_desktop_dark_1440x900.png');

    await setViewport(375, 812, true);
    await assertZeroOverflow('mobile-dark-375x812');
    await saveShot('agents_mobile_dark_375x812.png');

    await evalJs("window.__setScheme('light')");
    await new Promise((r) => setTimeout(r, 60));
    await assertZeroOverflow('mobile-light-375x812');
    await saveShot('agents_mobile_light_375x812.png');

    // Return to 1440x900 for interactive flows.
    await setViewport(1440, 900, false);

    // 1b. Canonical Rust wire-contract rendering: capability badges, pluralized actions, cwd, status,
    //     and live SSE `agent.event` tagged with `kind` triggering `refreshAll()`.
    const wireAudit = await evalJs<{ caps: string[]; body: string; detailMeta: string }>(`(() => ({
      caps: [...document.querySelectorAll('.ag-cap-tag')].map((e) => e.textContent?.trim() ?? ''),
      body: document.body.textContent ?? '',
      detailMeta: document.querySelector('.ag-detail-meta')?.textContent ?? '',
    }))()`);
    for (const cap of ['Questions', 'Elicitation', 'MCP', 'Usage', 'Quota']) {
      assert.ok(wireAudit.caps.includes(cap), `expected capability badge ${cap} in ${wireAudit.caps.join(',')}`);
    }
    assert.ok(wireAudit.body.includes('3 actions'), 'action count badge must be pluralized');
    assert.ok(wireAudit.body.includes('Interrupted'), 'interrupted SessionStatus must render distinctly');
    assert.ok(wireAudit.detailMeta.includes('/repo/impromptu'), 'session cwd must render in detail meta');

    const beforeSseGets = sessionsGetCount;
    assert.ok(sseClients.size >= 1, 'expected active SSE client for sess-01');
    const ssePayload = JSON.stringify({
      seq: 3,
      session_id: 'sess-01',
      runtime_id: 'claude',
      origin: 'claude',
      turn_id: 'turn-2',
      ts_ms: Date.now(),
      event: { kind: 'diff_updated', files: [{ path: 'plugins/agents/src/quota_wake.rs', status: 'modified', additions: 3, deletions: 1 }] },
    });
    for (const client of sseClients) {
      client.write(`event: agent.event\ndata: ${ssePayload}\n\n`);
    }
    const sseDeadline = Date.now() + 5_000;
    while (sessionsGetCount <= beforeSseGets && Date.now() < sseDeadline) {
      await new Promise((r) => setTimeout(r, 25));
    }
    assert.ok(sessionsGetCount > beforeSseGets, 'SSE agent.event with kind=diff_updated must trigger refreshAll()');

    // 2. Quota pills: verified reset_at_ms countdown + auto-resume 1/3 badge, and NO countdown on google:oauth bucket.
    const quotaAudit = await evalJs<{
      claudeHasReset: boolean;
      claudeWake: string;
      googleHasReset: boolean;
      googleText: string;
    }>(`(() => {
      const claude = document.querySelector('[data-bucket-key="anthropic:subscription:acct_9f21a0"]');
      const google = document.querySelector('[data-bucket-key="google:oauth:gemini_cli"]');
      return {
        claudeHasReset: Boolean(claude?.querySelector('[data-testid="quota-reset-countdown"]')),
        claudeWake: claude?.querySelector('[data-testid="quota-autoresume-badge"]')?.textContent ?? '',
        googleHasReset: Boolean(google?.querySelector('[data-testid="quota-reset-countdown"]')),
        googleText: google?.textContent ?? '',
      };
    })()`);
    assert.equal(quotaAudit.claudeHasReset, true);
    assert.match(quotaAudit.claudeWake, /Auto-resume 1\/3/);
    assert.equal(quotaAudit.googleHasReset, false, 'absent reset_at_ms must not render a fabricated countdown');
    assert.match(quotaAudit.googleText, /Rate limited/);

    // 3. Inline Permission (Allow once), AskUserQuestion (chip + Submit), and MCP Elicitation (schema form + Accept).
    await evalJs("document.querySelector('[data-testid=\"perm-allow-intr-perm-1\"]').click()");
    await waitFor("!document.querySelector('[data-testid=\"interaction-card-intr-perm-1\"]')", 'permission resolved');
    assert.deepEqual(interactionReplies[0], {
      id: 'intr-perm-1',
      decision: { interaction_id: 'intr-perm-1', verdict: 'allow_once' },
    });

    await evalJs("document.querySelector('[data-testid=\"question-opt-intr-q-1-policy-keep_20\"]').click()");
    await evalJs("document.querySelector('[data-testid=\"question-submit-intr-q-1\"]').click()");
    await waitFor("!document.querySelector('[data-testid=\"interaction-card-intr-q-1\"]')", 'question answered');
    assert.deepEqual(interactionReplies[1], {
      id: 'intr-q-1',
      decision: { interaction_id: 'intr-q-1', verdict: 'answer', answers: { policy: ['keep_20'] } },
    });

    await evalJs(`(() => {
      const inp = document.querySelector('[data-testid="elicit-field-intr-el-1-package"]');
      inp.value = 'impromptu_agents';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
      const chk = document.querySelector('[data-testid="elicit-field-intr-el-1-strict"]');
      chk.checked = true;
      chk.dispatchEvent(new Event('change', { bubbles: true }));
      document.querySelector('[data-testid="elicit-accept-intr-el-1"]').click();
    })()`);
    await waitFor("!document.querySelector('[data-testid=\"interaction-card-intr-el-1\"]')", 'elicitation accepted');
    assert.deepEqual(interactionReplies[2], {
      id: 'intr-el-1',
      decision: {
        interaction_id: 'intr-el-1',
        verdict: 'accept',
        content: { package: 'impromptu_agents', strict: true },
      },
    });

    // 4. File-level Checkpoint expand + two-step Revert -> Confirm revert.
    await evalJs("document.querySelector('[data-testid=\"checkpoint-expand-cp-001\"]').click()");
    await waitFor("Boolean(document.querySelector('[data-testid=\"checkpoint-files-cp-001\"]'))", 'checkpoint files expanded');
    await evalJs("document.querySelector('[data-testid=\"checkpoint-revert-cp-001\"]').click()");
    await waitFor("Boolean(document.querySelector('[data-testid=\"checkpoint-confirm-cp-001\"]'))", 'checkpoint confirm armed');
    await evalJs("document.querySelector('[data-testid=\"checkpoint-confirm-cp-001\"]').click()");
    await waitFor("Boolean(document.querySelector('[data-testid=\"checkpoint-revert-receipt\"]'))", 'checkpoint reverted');
    assert.deepEqual(revertCalls, [{ sessionId: 'sess-01', checkpointId: 'cp-001' }]);
    const receipt = await evalJs<string>(
      "document.querySelector('[data-testid=\"checkpoint-revert-receipt\"]').textContent",
    );
    assert.match(receipt, /1 restored, 1 removed/);
    const cp2Audit = await evalJs<{ text: string; disabled: boolean }>(`(() => ({
      text: document.querySelector('[data-testid="checkpoint-row-cp-002"]')?.textContent ?? '',
      disabled: Boolean(document.querySelector('[data-testid="checkpoint-revert-cp-002"]')?.disabled),
    }))()`);
    assert.ok(cp2Audit.text.includes('Superseded'), `cp-002 must display Superseded badge: ${cp2Audit.text}`);
    assert.equal(cp2Audit.disabled, true, 'superseded checkpoint Revert button must be disabled');

    // 5. Runtime Picker -> disabled Codex (`needs_binary` -> 1-click confirmed Install -> `needs_secret`
    //    -> write-only Secret Vault PUT -> Enable -> `ready`, with zero plaintext leak in DOM).
    const canarySecret = 'sk-proj-cdp-write-only-canary-7788';
    await evalJs("document.querySelector('imp-agents-view').selectRuntime('codex')");
    await waitFor(
      "document.querySelector('[data-testid=\"runtime-setup-banner\"]')?.getAttribute('data-setup-state') === 'needs_binary'",
      'codex needs_binary banner',
    );
    // Capture the opt-in Setup & Secret Vault drawer in Light mode too when capturing.
    await saveShot('agents_setup_vault_light_1440x900.png');
    assert.equal(
      await evalJs<boolean>("document.querySelector('[data-testid=\"launch-session-btn\"]').disabled"),
      true,
      'launch button must stay disabled while runtime is disabled / needs setup',
    );
    await evalJs("document.querySelector('[data-testid=\"install-binary-codex\"]').click()");
    await evalJs("document.querySelector('[data-testid=\"install-binary-codex\"]').click()");
    await waitFor(
      "document.querySelector('[data-testid=\"runtime-setup-banner\"]')?.getAttribute('data-setup-state') === 'needs_secret'",
      'codex transitions to needs_secret after install',
    );
    assert.equal(installCalls.length, 1);
    assert.equal(installCalls[0]?.body['confirmed'], true);

    await evalJs(`(() => {
      const inp = document.querySelector('[data-testid="secret-input-OPENAI_API_KEY"]');
      inp.value = ${JSON.stringify(canarySecret)};
      document.querySelector('[data-testid="secret-save-OPENAI_API_KEY"]').click();
    })()`);
    await waitFor(
      "document.querySelector('[data-testid=\"runtime-setup-banner\"]')?.getAttribute('data-setup-state') === 'ready'",
      'codex transitions to ready after write-only secret save',
    );
    assert.deepEqual(secretWrites, [{ plugin: 'codex', key: 'OPENAI_API_KEY', byteLen: canarySecret.length }]);
    assert.equal(getSecretAttempts, 0, 'UI must never issue GET on /api/plugins/*/secrets');
    const secretDomAudit = await evalJs<{ inputVal: string; leakedInHtml: boolean; fpShown: boolean }>(`(() => {
      const inp = document.querySelector('[data-testid="secret-input-OPENAI_API_KEY"]');
      return {
        inputVal: inp ? inp.value : '',
        leakedInHtml: document.documentElement.outerHTML.includes(${JSON.stringify(canarySecret)}),
        fpShown: document.body.textContent.includes('fp:9c4e21b8'),
      };
    })()`);
    assert.equal(secretDomAudit.inputVal, '', 'secret input must be scrubbed empty after save');
    assert.equal(secretDomAudit.leakedInHtml, false, 'plaintext secret must never appear anywhere in DOM');
    assert.equal(secretDomAudit.fpShown, true, 'non-reversible fingerprint badge must display');

    await evalJs("document.querySelector('[data-testid=\"runtime-enable-toggle\"]').click()");
    await waitFor(
      "document.querySelector('[data-testid=\"launch-session-btn\"]').disabled === false",
      'codex enabled and launchable',
    );

    // 6. Cancel scheduled quota auto-resume wake from quota pill.
    await evalJs("document.querySelector('[data-testid=\"quota-autoresume-cancel\"]').click()");
    await waitFor(
      "!document.querySelector('[data-testid=\"quota-autoresume-badge\"]')",
      'quota auto-resume badge cleared after cancel',
    );
    await waitFor(
      "document.querySelector('[data-testid=\"agents-notice\"]')?.textContent?.includes('Cancelled quota auto-resume')",
      'quota auto-resume cancel settled',
    );

    assert.deepEqual(errors, [], 'zero console errors or uncaught page exceptions across full CDP run');
  });

  it('task-365: 0ms per-action busy, working-toast morph, overlays, #promptDraft recovery, 409/500/taint rollback, offline & 401/unmount', async () => {
    const mkGate = <T,>() => {
      let resolve!: (v: T) => void;
      const promise = new Promise<T>((res) => { resolve = res; });
      return { promise, resolve };
    };
    const clearUiToasts = async (): Promise<void> => {
      await evalJs("for (const t of document.querySelectorAll('imp-toast')) { t.dismiss?.(); t.remove(); }");
    };
    const waitUntil = async (pred: () => boolean, label: string): Promise<void> => {
      for (let i = 0; i < 80; i += 1) {
        if (pred()) return;
        await new Promise((r) => setTimeout(r, 35));
      }
      assert.fail(`timed out waiting for ${label}`);
    };

    errors.length = 0;
    codexEnabled = false;
    codexInstalled = true;
    codexKeyPresent = true;
    wakeActive = true;
    revertedTo = null;
    pendingInteractions = [];
    turnPostCount = 0;
    const revertsBefore = revertCalls.length;

    await setViewport(1440, 900, false);
    await send('Page.navigate', { url: `${origin}/` });
    await waitFor("window.__agentsMounted === true && Boolean(document.querySelector('[data-testid=\"session-prompt-input\"]'))", 'remounted agents view');
    await evalJs("document.querySelector('imp-agents-view').selectRuntime('codex')");
    await waitFor("document.querySelector('[data-testid=\"runtime-setup-banner\"]')?.getAttribute('data-tone') === 'neutral'", 'codex disabled ready');
    await clearUiToasts();

    // 1. Gated prompt send -> 0ms busy + pending tape + working toast (duration 0), sibling enabled,
    //    live SSE preserved, 500 restores exact #promptDraft & morphs same <imp-toast> to danger.
    const g500 = mkGate<GateReply>();
    nextTurnGate = () => g500.promise;
    const t0Prompt = await evalJs<{
      val: string; disabled: boolean; busy: string | null; label: string;
      siblingDisabled: boolean; pendingText: string;
      toastCount: number; tone: string; dur: number; msg: string;
    }>(`(() => {
      const ta = document.querySelector('[data-testid="session-prompt-input"]');
      ta.value = '  exact prompt\\nline two  ';
      ta.dispatchEvent(new Event('input', { bubbles: true }));
      document.querySelector('[data-testid="session-prompt-submit"]').click();
      const btn = document.querySelector('[data-testid="session-prompt-submit"]');
      const ts = [...document.querySelectorAll('imp-toast')].filter((t) => !t.dismissed);
      window.__wt = ts[0] ?? null;
      return {
        val: document.querySelector('[data-testid="session-prompt-input"]').value,
        disabled: btn.disabled,
        busy: btn.getAttribute('aria-busy'),
        label: btn.textContent,
        siblingDisabled: document.querySelector('[data-testid="runtime-enable-toggle"]').disabled,
        pendingText: document.querySelector('[data-testid="session-tape-pending"]')?.textContent ?? '',
        toastCount: ts.length,
        tone: ts[0]?.tone ?? '',
        dur: ts[0]?.duration ?? -1,
        msg: ts[0]?.message ?? '',
      };
    })()`);
    assert.equal(t0Prompt.val, '');
    assert.equal(t0Prompt.disabled, true);
    assert.equal(t0Prompt.busy, 'true');
    assert.equal(t0Prompt.label, 'Sending…');
    assert.equal(t0Prompt.siblingDisabled, false);
    assert.ok(t0Prompt.pendingText.includes('exact prompt\nline two'));
    assert.equal(t0Prompt.toastCount, 1);
    assert.equal(t0Prompt.tone, 'info');
    assert.equal(t0Prompt.dur, 0);
    assert.equal(t0Prompt.msg, 'Sending prompt…');
    await waitUntil(() => turnPostCount === 1, 'first turn POST received');

    const sseFrame = JSON.stringify({
      seq: 3, session_id: 'sess-01', runtime_id: 'claude', origin: 'claude', ts_ms: Date.now(),
      event: { kind: 'message_delta', role: 'assistant', delta: 'Live SSE during gated prompt' },
    });
    for (const c of sseClients) c.write(`event: agent.event\ndata: ${sseFrame}\n\n`);
    await waitFor("document.querySelector('[data-testid=\"session-tape\"]')?.textContent?.includes('Live SSE during gated prompt')", 'SSE event rendered');

    g500.resolve({ status: 500, body: { ok: false, code: 'internal', error: 'backend boom 500' } });
    await waitFor("window.__wt?.tone === 'danger'", 'prompt toast morphed to danger');
    const after500 = await evalJs<{
      val: string; hasPending: boolean; hasSse: boolean; sameEl: boolean; count: number; msg: string; dur: number; disabled: boolean;
    }>(`(() => {
      const ts = [...document.querySelectorAll('imp-toast')].filter((t) => !t.dismissed);
      return {
        val: document.querySelector('[data-testid="session-prompt-input"]').value,
        hasPending: Boolean(document.querySelector('[data-testid="session-tape-pending"]')),
        hasSse: document.querySelector('[data-testid="session-tape"]').textContent.includes('Live SSE during gated prompt'),
        sameEl: ts[0] === window.__wt,
        count: ts.length,
        msg: window.__wt.message,
        dur: window.__wt.duration,
        disabled: document.querySelector('[data-testid="session-prompt-submit"]').disabled,
      };
    })()`);
    assert.equal(after500.val, '  exact prompt\nline two  ');
    assert.equal(after500.hasPending, false);
    assert.equal(after500.hasSse, true);
    assert.equal(after500.sameEl, true);
    assert.equal(after500.count, 1);
    assert.equal(after500.msg, 'backend boom 500');
    assert.equal(after500.dur, 5000);
    assert.equal(after500.disabled, false);
    await clearUiToasts();

    // 2. Network drop restores exact draft; busy re-submit retains newly typed draft.
    const gDrop = mkGate<GateReply>();
    nextTurnGate = () => gDrop.promise;
    await evalJs(`(() => {
      const origFetch = window.fetch;
      window.__dropTurnFetches = 0;
      window.fetch = (...args) => {
        if (String(args[0]).includes('/sessions/sess-01/turn')) window.__dropTurnFetches += 1;
        return origFetch.apply(window, args);
      };
      window.__restoreFetch = () => { window.fetch = origFetch; };
      const ta = document.querySelector('[data-testid="session-prompt-input"]');
      ta.value = 'network-drop draft';
      ta.dispatchEvent(new Event('input', { bubbles: true }));
      document.querySelector('[data-testid="session-prompt-submit"]').click();
      window.__wt = [...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed);
    })()`);
    await waitUntil(() => turnPostCount === 2, 'network-drop POST received');
    gDrop.resolve({ drop: true });
    await waitFor("window.__wt?.tone === 'danger'", 'network-drop toast morphed to danger');
    nextTurnGate = null;
    // Chromium drains/retries reused idle HTTP/1.1 keep-alive sockets on empty-response close; UI issues 1 fetch.
    const dropTurnFetches = await evalJs<number>('(() => { window.__restoreFetch(); return window.__dropTurnFetches; })()');
    assert.equal(dropTurnFetches, 1, 'UI must issue strictly one turn fetch on network drop');
    const turnsAfterDrop = turnPostCount;
    assert.ok(turnsAfterDrop >= 2 && turnsAfterDrop <= 8, `unexpected turnPostCount after drop: ${turnsAfterDrop}`);
    assert.equal(await evalJs<string>("document.querySelector('[data-testid=\"session-prompt-input\"]').value"), 'network-drop draft');
    await clearUiToasts();

    const gBusy = mkGate<GateReply>();
    nextTurnGate = () => gBusy.promise;
    const busyDraft = await evalJs<string>(`(() => {
      const ta = document.querySelector('[data-testid="session-prompt-input"]');
      ta.value = 'first ok';
      ta.dispatchEvent(new Event('input', { bubbles: true }));
      const stale = document.querySelector('[data-testid="session-prompt-submit"]');
      stale.click();
      window.__wt = [...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed);
      const ta2 = document.querySelector('[data-testid="session-prompt-input"]');
      ta2.value = '  queued draft while busy  ';
      ta2.dispatchEvent(new Event('input', { bubbles: true }));
      stale.dispatchEvent(new MouseEvent('click', { bubbles: true }));
      document.querySelector('[data-testid="session-prompt-submit"]').dispatchEvent(new MouseEvent('click', { bubbles: true }));
      return document.querySelector('[data-testid="session-prompt-input"]').value;
    })()`);
    assert.equal(busyDraft, '  queued draft while busy  ');
    await waitUntil(() => turnPostCount === turnsAfterDrop + 1, 'busy-test turn POST received');
    gBusy.resolve({ status: 200, body: { ok: true, turn_id: 'turn-ok' } });
    await waitFor("window.__wt?.tone === 'ok' && !document.querySelector('[data-testid=\"session-tape-pending\"]')", 'prompt settled ok');
    assert.equal(turnPostCount, turnsAfterDrop + 1, 'duplicate submit while busy must be dropped');
    assert.equal(await evalJs<string>("document.querySelector('[data-testid=\"session-prompt-input\"]').value"), '  queued draft while busy  ');
    assert.equal(await evalJs<string>('window.__wt.message'), 'Prompt sent.');
    await clearUiToasts();

    // 3. Runtime toggle 0ms overlay: 409 rollback + warn + re-sync; E_TAINT_BLOCKED rollback + danger; ok + Undo.
    const getsBefore409 = runtimesGetCount;
    const g409 = mkGate<GateReply | null>();
    nextToggleGate = () => g409.promise;
    const t0Toggle = await evalJs<{ bannerTone: string | null; busy: string | null; label: string; toastTone: string; dur: number }>(`(() => {
      document.querySelector('[data-testid="runtime-enable-toggle"]').click();
      const ts = [...document.querySelectorAll('imp-toast')].filter((t) => !t.dismissed);
      window.__wt = ts[0];
      const btn = document.querySelector('[data-testid="runtime-enable-toggle"]');
      return {
        bannerTone: document.querySelector('[data-testid="runtime-setup-banner"]').getAttribute('data-tone'),
        busy: btn.getAttribute('aria-busy'),
        label: btn.textContent,
        toastTone: ts[0]?.tone ?? '',
        dur: ts[0]?.duration ?? -1,
      };
    })()`);
    assert.deepEqual(t0Toggle, { bannerTone: 'ok', busy: 'true', label: 'Enabling…', toastTone: 'info', dur: 0 });
    g409.resolve({ status: 409, body: { ok: false, code: 'E_CAS_CONFLICT', error: 'runtime changed concurrently' } });
    await waitFor("window.__wt?.tone === 'warn'", '409 toast morphed to warn');
    await waitUntil(() => runtimesGetCount > getsBefore409, '409 triggered refreshAll re-sync');
    assert.equal(await evalJs<string | null>("document.querySelector('[data-testid=\"runtime-setup-banner\"]').getAttribute('data-tone')"), 'neutral');
    assert.equal(await evalJs<string | null>("document.querySelector('[data-testid=\"agents-notice\"]').getAttribute('data-code')"), 'E_CAS_CONFLICT');
    assert.equal(await evalJs<boolean>("document.querySelector('[data-testid=\"session-tape\"]').textContent.includes('Live SSE during gated prompt')"), true);
    await clearUiToasts();

    const gTaint = mkGate<GateReply | null>();
    nextToggleGate = () => gTaint.promise;
    await evalJs(`(() => {
      document.querySelector('[data-testid="runtime-enable-toggle"]').click();
      window.__wt = [...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed);
    })()`);
    gTaint.resolve({ status: 403, body: { ok: false, code: 'E_TAINT_BLOCKED', error: 'blocked by taint policy' } });
    await waitFor("window.__wt?.tone === 'danger'", 'taint toast morphed to danger');
    assert.equal(await evalJs<string>('window.__wt.description'), 'E_TAINT_BLOCKED');
    assert.equal(await evalJs<string | null>("document.querySelector('[data-testid=\"runtime-setup-banner\"]').getAttribute('data-tone')"), 'neutral');
    await clearUiToasts();

    const gOk = mkGate<GateReply | null>();
    nextToggleGate = () => gOk.promise;
    await evalJs(`(() => {
      document.querySelector('[data-testid="runtime-enable-toggle"]').click();
      window.__wt = [...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed);
    })()`);
    gOk.resolve(null);
    await waitFor("window.__wt?.tone === 'ok' && window.__wt?.undo === true", 'toggle ok + Undo toast');
    await evalJs("window.__wt.querySelector('button[data-kind=\"undo\"]').click()");
    await waitFor("document.querySelector('[data-testid=\"runtime-setup-banner\"]').getAttribute('data-tone') === 'neutral' && !document.querySelector('[data-testid=\"runtime-enable-toggle\"]').disabled", 'toggle undo settled');
    await clearUiToasts();

    // 4. Quota wake cancel 0ms hide + 500 rollback.
    const gWake = mkGate<GateReply | null>();
    nextWakeGate = () => gWake.promise;
    const hiddenAt0 = await evalJs<boolean>(`(() => {
      document.querySelector('[data-testid="quota-autoresume-cancel"]').click();
      window.__wt = [...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed);
      return !document.querySelector('[data-testid="quota-autoresume-badge"]');
    })()`);
    assert.equal(hiddenAt0, true);
    gWake.resolve({ status: 500, body: { ok: false, error: 'wake cancel failed' } });
    await waitFor("window.__wt?.tone === 'danger' && Boolean(document.querySelector('[data-testid=\"quota-autoresume-badge\"]'))", 'wake restored on 500');
    await clearUiToasts();

    // 5. Offline gate fails fast with E_OFFLINE_ONE_WAY without faking completion or dropping draft.
    const offlineRes = await evalJs<{ code: string | null; tone: string; desc: string; draft: string; hasReceipt: boolean }>(`(() => {
      window.__agentsSync.value = { ...window.__agentsSync.peek(), phase: 'offline', state: 'offline' };
      const ta = document.querySelector('[data-testid="session-prompt-input"]');
      ta.value = 'stay offline';
      ta.dispatchEvent(new Event('input', { bubbles: true }));
      document.querySelector('[data-testid="session-prompt-submit"]').click();
      document.querySelector('[data-testid="checkpoint-revert-cp-001"]').click();
      document.querySelector('[data-testid="checkpoint-confirm-cp-001"]').click();
      const t = [...document.querySelectorAll('imp-toast')].find((x) => !x.dismissed);
      return {
        code: document.querySelector('[data-testid="agents-notice"]')?.getAttribute('data-code') ?? null,
        tone: t?.tone ?? '',
        desc: t?.description ?? '',
        draft: document.querySelector('[data-testid="session-prompt-input"]').value,
        hasReceipt: Boolean(document.querySelector('[data-testid="checkpoint-revert-receipt"]')),
      };
    })()`);
    assert.deepEqual(offlineRes, { code: 'E_OFFLINE_ONE_WAY', tone: 'warn', desc: 'E_OFFLINE_ONE_WAY', draft: 'stay offline', hasReceipt: false });
    assert.equal(turnPostCount, turnsAfterDrop + 1);
    assert.equal(revertCalls.length, revertsBefore);
    await evalJs("window.__agentsSync.value = { ...window.__agentsSync.peek(), phase: 'live', state: 'live' }");
    await clearUiToasts();

    // 6. 401 dismisses persistent working toast & restores overlay/draft; unmount/abort dismisses working toast.
    const g401 = mkGate<GateReply>();
    nextTurnGate = () => g401.promise;
    await evalJs(`(() => {
      document.querySelector('[data-testid="session-prompt-submit"]').click();
      window.__wt = [...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed);
    })()`);
    await waitUntil(() => turnPostCount === turnsAfterDrop + 2, '401 turn POST received');
    g401.resolve({ status: 401, body: { ok: false, code: 'auth_required', error: 'auth expired' } });
    await waitFor("window.__wt?.dismissed === true && !document.querySelector('[data-testid=\"session-tape-pending\"]')", '401 dismissed working toast');
    assert.equal(await evalJs<string>("document.querySelector('[data-testid=\"session-prompt-input\"]').value"), 'stay offline');
    assert.equal(await evalJs<number>("[...document.querySelectorAll('imp-toast')].filter((t) => !t.dismissed).length"), 0);

    const gAbort = mkGate<GateReply | null>();
    nextToggleGate = () => gAbort.promise;
    const dismissedOnAbort = await evalJs<boolean>(`(() => {
      document.querySelector('[data-testid="runtime-enable-toggle"]').click();
      const wt = [...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed);
      const wasPersistent = wt?.duration === 0;
      window.__agentsAbort();
      return Boolean(wasPersistent && wt?.dismissed);
    })()`);
    assert.equal(dismissedOnAbort, true);
    gAbort.resolve({ status: 500, body: { ok: false, error: 'late after unmount' } });
    await new Promise((r) => setTimeout(r, 60));
    assert.equal(await evalJs<number>("[...document.querySelectorAll('imp-toast')].filter((t) => !t.dismissed).length"), 0);
    assert.deepEqual(errors, [], 'zero console.error or uncaught exceptions during optimistic-UI CDP run');
  });

  it('task-443: dual-track CLI login/device-code/logout, Share/Delete confirm-gate, mode rollback, Verify both, SSE preserveDom, offline, sign-out wipe & 44px LTR/RTL', async () => {
    const trustedClick = async (selector: string): Promise<void> => {
      await waitFor(`(() => { const e = document.querySelector(${JSON.stringify(selector)}); return Boolean(e && !e.disabled); })()`, `enabled selector ${selector}`);
      const pt = await evalJs<{ x: number; y: number; w: number; h: number }>(`(async () => {
        document.querySelector(${JSON.stringify(selector)})?.scrollIntoView({ block: 'center', inline: 'center' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const el = document.querySelector(${JSON.stringify(selector)});
        if (!el) return { x: 0, y: 0, w: 0, h: 0 };
        const r = el.getBoundingClientRect();
        return { x: r.left + r.width / 2, y: r.top + r.height / 2, w: r.width, h: r.height };
      })()`);
      assert.ok(pt.w > 0 && pt.h > 0, `expected visible rect for ${selector}: ${JSON.stringify(pt)}`);
      await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
      await send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
      await send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
    };
    const confirmTrusted = async (part: string): Promise<void> => {
      await waitFor("Boolean(document.querySelector('imp-confirm-gate[open]'))", `confirm gate ${part}`);
      const title = await evalJs<string>("document.querySelector('imp-confirm-gate[open]').title");
      assert.ok(title.includes(part), `expected "${part}" in "${title}"`);
      await trustedClick('imp-confirm-gate[open] [data-part="confirm"]');
      await waitFor("!document.querySelector('imp-confirm-gate[open]')", `gate closed ${part}`);
      assert.equal(await evalJs<number>("[...document.querySelectorAll('[inert]')].filter((e) => !e.hidden && !e.closest('[hidden]') && getComputedStyle(e).display !== 'none' && !e.matches('imp-toast[data-state=\"exiting\"]')).length"), 0, '0 stuck inert');
    };
    const waitUntil = async (pred: () => boolean, label: string, ms = 5_000): Promise<void> => {
      const end = Date.now() + ms;
      while (Date.now() < end) {
        if (pred()) return;
        await new Promise((r) => setTimeout(r, 30));
      }
      assert.fail(`timed out waiting for ${label}`);
    };

    errors.length = 0;
    codexEnabled = true;
    codexInstalled = true;
    codexKeyPresent = true;
    codexCliAuth = false;
    codexMode = 'auto';
    codexShareable = true;
    codexAuthSession = null;
    codexNextAuthMode = 'insecure';
    codexVerifyMode = 'partial';
    acpDualFixture = true;
    acpSharedKey = false;
    authPosts.length = 0;
    authPollUrls.length = 0;
    authCancels.length = 0;
    verifyPosts.length = 0;
    settingsPatches.length = 0;
    secretDeletes.length = 0;

    await setViewport(1440, 900, false);
    await send('Page.navigate', { url: `${origin}/` });
    await waitFor("window.__agentsMounted === true && Boolean(document.querySelector('[data-testid=\"runtime-setup-banner\"]'))", 'agents mounted');
    await evalJs("localStorage.clear(); document.querySelector('imp-agents-view').selectRuntime('codex');");
    await waitFor("Boolean(document.querySelector('[data-testid=\"runtime-setup-toggle\"]'))", 'setup toggle');

    // Symmetric open -> draft -> close (wipes draft) -> reopen.
    await evalJs("document.querySelector('[data-testid=\"runtime-setup-toggle\"]').click()");
    await waitFor("Boolean(document.querySelector('[data-testid=\"cli-device-login\"]'))", 'lazy setup drawer open');
    const sym = await evalJs<{ e1: string | null; e2: string | null; e3: string | null; draftAfter: string }>(`(() => {
      const t = () => document.querySelector('[data-testid="runtime-setup-toggle"]');
      const e1 = t().getAttribute('aria-expanded');
      const inp = document.querySelector('[data-testid="secret-input-OPENAI_API_KEY"]');
      inp.value = 'sk-collapse-leak';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
      t().click();
      const e2 = t().getAttribute('aria-expanded');
      t().click();
      const e3 = t().getAttribute('aria-expanded');
      return { e1, e2, e3, draftAfter: document.querySelector('[data-testid="secret-input-OPENAI_API_KEY"]').value };
    })()`);
    assert.deepEqual(sym, { e1: 'true', e2: 'false', e3: 'true', draftAfter: '' }, 'collapse must wipe secret draft');

    // Sign in confirm-gate: untrusted click rejected, Cancel aborts, trusted rejects non-HTTPS, Escape cancels.
    await trustedClick('[data-testid="cli-sign-in"]');
    await waitFor("Boolean(document.querySelector('imp-confirm-gate[open]'))", 'sign-in gate');
    await evalJs("document.querySelector('imp-confirm-gate[open] [data-part=\"confirm\"]').click()");
    await new Promise((r) => setTimeout(r, 40));
    assert.equal(authPosts.length, 0, 'untrusted click must not confirm');
    await trustedClick('imp-confirm-gate[open] [data-part="cancel"]');
    await waitFor("!document.querySelector('imp-confirm-gate[open]')", 'gate cancelled');
    assert.equal(authPosts.length, 0);

    await trustedClick('[data-testid="cli-sign-in"]');
    await confirmTrusted('Sign in');
    await waitFor("Boolean(document.querySelector('[data-testid=\"setup-auth-challenge\"]'))", 'insecure challenge');
    assert.equal(await evalJs<boolean>("Boolean(document.querySelector('[data-testid=\"auth-challenge-link\"]'))"), false, 'non-HTTPS link dropped');
    await evalJs("document.querySelector('[data-testid=\"auth-cancel-btn\"]').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))");
    await waitUntil(() => authCancels.length === 1, 'Escape cancel POST');
    await waitFor("!document.querySelector('[data-testid=\"setup-auth-challenge\"]') && Boolean(document.querySelector('[data-testid=\"runtime-setup-panel\"]'))", 'challenge wiped, drawer open');

    // Device-code flow + SSE preserveDom (draft + focus + challenge) + poll without ?refresh=1 -> completed.
    codexNextAuthMode = 'device';
    await trustedClick('[data-testid="cli-device-login"]');
    await confirmTrusted('Start device code');
    await waitFor("document.querySelector('[data-testid=\"auth-user-code\"]')?.textContent === 'AGCD-4321'", 'device code');
    assert.equal(await evalJs<string | null>("document.querySelector('[data-testid=\"auth-challenge-link\"]')?.getAttribute('href')"), 'https://auth.example.com/device');
    assert.equal(await evalJs<boolean>("JSON.stringify(Object.entries(localStorage)).includes('AGCD-4321') || location.href.includes('AGCD-4321')"), false);
    await evalJs(`(() => {
      const inp = document.querySelector('[data-testid="secret-input-OPENAI_API_KEY"]');
      inp.focus();
      inp.value = 'sk-ag-draft-9';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
    })()`);
    const getsBefore = sessionsGetCount;
    const sseEv = JSON.stringify({ seq: 99, session_id: 'sess-01', runtime_id: 'claude', origin: 'claude', ts_ms: Date.now(), event: { kind: 'diff_updated', files: [] } });
    for (const c of sseClients) c.write(`event: agent.event\ndata: ${sseEv}\n\n`);
    await waitUntil(() => sessionsGetCount > getsBefore && authPollUrls.length >= 1, 'SSE refresh + active poll');
    assert.equal(authPollUrls.some((u) => u.includes('refresh=1')), false, 'active poll must omit ?refresh=1');
    const kept = await evalJs<{ val: string; code: string | null; focused: boolean }>(`(() => {
      const inp = document.querySelector('[data-testid="secret-input-OPENAI_API_KEY"]');
      return {
        val: inp?.value ?? '',
        code: document.querySelector('[data-testid="auth-user-code"]')?.textContent ?? null,
        focused: document.activeElement === inp,
      };
    })()`);
    assert.deepEqual(kept, { val: 'sk-ag-draft-9', code: 'AGCD-4321', focused: true });

    codexCliAuth = true;
    codexAuthSession = { ...codexAuthSession!, state: 'completed', message: 'Signed in to codex CLI.' };
    await waitFor("document.querySelector('.ag-setup-pill')?.textContent === 'CLI + API ready' && !document.querySelector('[data-testid=\"setup-auth-challenge\"]')", 'CLI + API ready');
    assert.equal(await evalJs<boolean>("document.body.textContent.includes('AGCD-4321')"), false);

    // credential_mode 0ms switch + toast morph + 500 rollback.
    let resPatch!: (r: GateReply | null) => void;
    nextPatchGate = () => new Promise((r) => { resPatch = r; });
    const m0 = await evalJs<{ pressed: string | null; dur: number | undefined }>(`(() => {
      for (const t of document.querySelectorAll('imp-toast')) { t.dismiss?.(); t.remove(); }
      document.querySelector('[data-testid="credential-mode-cli_login"]').click();
      window.__agWt = [...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed);
      return {
        pressed: document.querySelector('[data-testid="credential-mode-cli_login"]').getAttribute('aria-pressed'),
        dur: window.__agWt?.duration,
      };
    })()`);
    assert.deepEqual(m0, { pressed: 'true', dur: 0 });
    await waitUntil(() => settingsPatches.length === 1, 'mode PATCH sent');
    resPatch(null);
    await waitFor("window.__agWt?.tone === 'ok' && !document.querySelector('[data-testid=\"credential-mode-api_key\"]').disabled", 'mode ok');

    nextPatchGate = () => new Promise((r) => { resPatch = r; });
    await evalJs(`(() => {
      for (const t of document.querySelectorAll('imp-toast')) { t.dismiss?.(); t.remove(); }
      document.querySelector('[data-testid="credential-mode-api_key"]').click();
      window.__agWt = [...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed);
    })()`);
    await waitUntil(() => settingsPatches.length === 2, 'mode fail PATCH sent');
    resPatch({ status: 500, body: { ok: false, error: 'patch boom' } });
    await waitFor("window.__agWt?.tone === 'danger' && document.querySelector('[data-testid=\"credential-mode-cli_login\"]').getAttribute('aria-pressed') === 'true'", 'mode rollback');

    // Verify CLI, Verify API key, Verify both (partial + full).
    await evalJs("document.querySelector('[data-testid=\"verify-cli-btn\"]').click()");
    await waitFor("document.querySelector('[data-testid=\"setup-verify-receipt\"]')?.textContent?.includes('CLI verified.')", 'verify cli');
    await evalJs("document.querySelector('[data-testid=\"verify-api-btn\"]').click()");
    await waitFor("document.querySelector('[data-testid=\"setup-verify-receipt\"]')?.textContent?.includes('API verified.')", 'verify api');
    await evalJs("document.querySelector('[data-testid=\"verify-both-btn\"]').click()");
    await waitFor("document.querySelector('[data-testid=\"setup-verify-receipt\"]')?.textContent?.includes('OPENAI_API_KEY: Failed')", 'verify both partial');
    assert.ok(await evalJs<boolean>("document.querySelector('[data-testid=\"setup-verify-receipt\"]').textContent.includes('CLI: OK')"));
    codexVerifyMode = 'full';
    await evalJs("document.querySelector('[data-testid=\"verify-both-btn\"]').click()");
    await waitFor("document.querySelector('[data-testid=\"setup-verify-receipt\"]')?.textContent?.includes('OPENAI_API_KEY: OK')", 'verify both full');
    assert.deepEqual(verifyPosts.map((v) => v['target']), ['auth', 'secret', 'both', 'both']);

    // Offline flip immediately disables setup controls and surfaces E_OFFLINE_ONE_WAY.
    const off = await evalJs<Record<string, unknown>>(`(() => {
      window.__agentsSync.value = { ...window.__agentsSync.peek(), phase: 'offline', state: 'offline' };
      const dis = (id) => Boolean(document.querySelector('[data-testid="' + id + '"]')?.disabled);
      const r = {
        code: document.querySelector('[data-testid="setup-offline-note"]')?.getAttribute('data-code') ?? null,
        signIn: dis('cli-sign-in'),
        device: dis('cli-device-login'),
        signOut: dis('cli-sign-out'),
        del: dis('secret-delete-OPENAI_API_KEY'),
        mode: dis('credential-mode-auto'),
        ver: dis('verify-both-btn'),
      };
      window.__agentsSync.value = { ...window.__agentsSync.peek(), phase: 'live', state: 'live' };
      return { ...r, back: !dis('cli-sign-out') };
    })()`);
    assert.deepEqual(off, { code: 'E_OFFLINE_ONE_WAY', signIn: true, device: true, signOut: true, del: true, mode: true, ver: true, back: true });

    // 1440x900, 443x862, 375x812 x LTR & RTL: 0px overflow & >= 44x44px hit boxes in setup drawer.
    for (const vp of [
      { w: 1440, h: 900, m: false },
      { w: 443, h: 862, m: true },
      { w: 375, h: 812, m: true },
    ]) {
      await setViewport(vp.w, vp.h, vp.m);
      await send('Emulation.setTouchEmulationEnabled', { enabled: vp.m });
      for (const dir of ['ltr', 'rtl'] as const) {
        const chk = await evalJs<{ docOv: number; scOv: number; small: string[] }>(`(async () => {
          document.documentElement.dir = ${JSON.stringify(dir)};
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const de = document.documentElement;
          const sc = document.querySelector('.ag-scroll');
          const panel = document.querySelector('[data-testid="runtime-setup-panel"]');
          const small = [];
          if (${vp.m}) {
            for (const el of panel.querySelectorAll('button, a[href], input')) {
              const r = el.getBoundingClientRect();
              if (r.width === 0 && r.height === 0) continue;
              if (r.width < 43.5 || r.height < 43.5) {
                small.push((el.getAttribute('data-testid') || el.textContent?.trim() || el.tagName) + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
              }
            }
          }
          return { docOv: de.scrollWidth - de.clientWidth, scOv: sc.scrollWidth - sc.clientWidth, small };
        })()`);
        assert.equal(chk.docOv, 0, `doc overflow ${vp.w}x${vp.h} ${dir}`);
        assert.equal(chk.scOv, 0, `scroll overflow ${vp.w}x${vp.h} ${dir}`);
        assert.deepEqual(chk.small, [], `hit boxes < 44x44px at ${vp.w}x${vp.h} ${dir}`);
        if (dir === 'ltr' && (vp.w === 1440 || vp.w === 375)) {
          if (vp.w === 1440) {
            const recH = await evalJs<number>(`document.querySelector('[data-testid="setup-verify-receipt"]')?.getBoundingClientRect().height ?? 0`);
            assert.ok(recH > 0 && recH <= 80, `verify receipt must stay compact (got ${recH}px)`);
          }
          await evalJs(`document.querySelector('[data-testid="runtime-setup-banner"]')?.scrollIntoView({ block: 'start' })`);
          await saveShot(`agents_dual_track_${vp.w}.png`);
        }
      }
    }
    await setViewport(1440, 900, false);
    await send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await evalJs("document.documentElement.dir = 'ltr'");

    // Sign out keeps API key; Delete key keeps CLI sign-in; Share from <plugin> grants key.
    await trustedClick('[data-testid="cli-sign-out"]');
    await confirmTrusted('Sign out');
    await waitFor("document.querySelector('.ag-setup-pill')?.textContent === 'API key saved'", 'sign out keeps API key');
    assert.equal(secretDeletes.length, 0);

    codexNextAuthMode = 'immediate_ok';
    await trustedClick('[data-testid="cli-sign-in"]');
    await confirmTrusted('Sign in');
    await waitFor("document.querySelector('.ag-setup-pill')?.textContent === 'CLI + API ready'", 're-signed in');

    await trustedClick('[data-testid="secret-delete-OPENAI_API_KEY"]');
    await confirmTrusted('Delete OPENAI_API_KEY');
    await waitFor("document.querySelector('.ag-setup-pill')?.textContent === 'CLI signed in'", 'delete key keeps CLI');
    assert.equal(secretDeletes.length, 1);

    await trustedClick('[data-testid="secret-grant-OPENAI_API_KEY"]');
    await confirmTrusted('Share OPENAI_API_KEY from models');
    await waitFor("document.querySelector('.ag-setup-pill')?.textContent === 'CLI + API ready'", 'share grant restored key');

    // Sign-out (authRequired) wipes active challenge AND secret draft from DOM immediately.
    codexNextAuthMode = 'wipe';
    await trustedClick('[data-testid="cli-device-login"]');
    await confirmTrusted('Start device code');
    await waitFor("document.querySelector('[data-testid=\"auth-user-code\"]')?.textContent === 'AGWP-9999'", 'wipe challenge');
    const wiped = await evalJs<{ hasCh: boolean; leaked: boolean; draft: string }>(`(() => {
      const inp = document.querySelector('[data-testid="secret-input-OPENAI_API_KEY"]');
      inp.value = 'sk-wipe-me';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
      window.__agentsSync.value = { ...window.__agentsSync.peek(), authRequired: true };
      return {
        hasCh: Boolean(document.querySelector('[data-testid="setup-auth-challenge"]')),
        leaked: document.body.textContent.includes('AGWP-9999'),
        draft: document.querySelector('[data-testid="secret-input-OPENAI_API_KEY"]')?.value ?? '',
      };
    })()`);
    assert.deepEqual(wiped, { hasCh: false, leaked: false, draft: '' }, 'authRequired must wipe challenge and secret draft from DOM');

    // ACP per-preset CLI login commands alongside scoped shareable key.
    await evalJs("window.__agentsSync.value = { ...window.__agentsSync.peek(), authRequired: false }; document.querySelector('imp-agents-view').selectRuntime('acp');");
    await waitFor("Boolean(document.querySelector('[data-testid=\"secret-grant-ANTHROPIC_API_KEY\"]'))", 'acp drawer');
    const acpCmds = await evalJs<string[]>("[...document.querySelectorAll('[data-testid=\"setup-preset-row\"] .ag-cmd-preview')].map((e) => e.textContent)");
    assert.deepEqual(acpCmds, ['gemini', 'opencode auth login']);

    await evalJs('window.__agentsAbort()');
    assert.deepEqual(errors, [], 'zero console.error or uncaught exceptions in task-443 CDP run');
  });
});
