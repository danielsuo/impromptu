// What a person would do with each `imp` command, run for real by map_cli.ts.
//
// Every scenario gets its own throwaway home, recording stand-ins for host
// tools (systemctl, tailscale, brew, ...), and no network. Each step states
// what it expects; only then do the options it used count as run. When a new
// command or option fails the `--cli --check` gate, add it here.
// Runtime: Node.js >= 22.18 (native erasable TypeScript).

import {execFileSync, spawnSync} from 'node:child_process';
import {existsSync, mkdirSync, readFileSync, readdirSync} from 'node:fs';
import {createServer, type IncomingMessage, type ServerResponse} from 'node:http';
import {dirname, join, relative} from 'node:path';

import {type Box, freePort, type RunResult, type Scenario} from './map_cli.ts';

/** Starts a loopback HTTP server that is closed when the scenario ends. */
async function serveHttp(b: Box, fn: (req: IncomingMessage, body: string, res: ServerResponse) => void): Promise<string> {
  const s = createServer((req, res) => {
    let body = '';
    req.on('data', (c: Uint8Array) => (body += Buffer.from(c).toString('utf8')));
    req.on('end', () => fn(req, body, res));
  });
  await new Promise<void>((ok) => s.listen(0, '127.0.0.1', ok));
  b.defer(() => {
    s.closeAllConnections();
    s.close();
  });
  const a = s.address();
  return `http://127.0.0.1:${typeof a === 'object' && a ? a.port : 0}`;
}

const reply = (res: ServerResponse, code: number, v: unknown): void => {
  res.writeHead(code, {'content-type': 'application/json'});
  res.end(JSON.stringify(v));
};

/** SQLite helper binary that `imp state mirror` and `migrate` call. */
function storeBin(b: Box): string {
  const p = process.env['IMP_STORE_BIN'] || join(dirname(b.impBin), 'impromptu-store');
  if (!existsSync(p)) {
    throw new Error(`missing ${p}; run: cargo build -p impromptu_store --features sqlite --bin impromptu-store`);
  }
  return p;
}

const general: Scenario = {
  name: 'general',
  run: async (b) => {
    await b.run([], {out: /imp up/});
    for (const args of [['version'], ['version', '--short'], ['status'], ['-v', 'status'], ['--verbose', 'status']]) {
      await b.run(args, {out: /\d+\.\d+\.\d+/});
    }
    await b.run(['version', '--json'], {json: (v: any) => v.package === 'impromptu' && !!v.version});
    // Both exit non-zero when the binary was built outside a git checkout.
    const sha = (await b.run(['version', '--json'])).json?.commit as string | null;
    if (sha) {
      await b.run(['version', '--commit'], {out: new RegExp(`^${sha}\\s*$`)});
      await b.run(['version', '--commit-url'], {out: new RegExp(`^https://.*${sha}\\s*$`)});
    }
    await b.run(['--agent', 'version'], {json: (v: any) => v.package === 'impromptu', check: (r) => r.out.trim().split('\n').length === 1});
    await b.run(['--output-format', 'text', 'version', '--short'], {out: /^\d/});
    await b.run(['--output-format=json', 'version'], {json: (v: any) => v.package === 'impromptu'});
    await b.run(['--output-format=jsonl', 'run', '-p', 'hello'], {out: /^\{/});
    await b.run(['help'], {out: /Lifecycle/});
    await b.run(['help', 'status'], {out: /--strict/});

    await b.run(['status', '--json'], {json: (v: any) => v.triad.running === false});
    await b.run(['status', '--check', '--json'], {json: (v) => !!v.doctor});
    await b.run(['status', '--strict'], {out: /stopped/});
    await b.run(['status', '--data-dir', b.path('elsewhere'), '--json'], {json: (v) => JSON.stringify(v).includes('elsewhere')});

    const cfg = b.write('my.toml', '[models]\ndefault = "echo"\n');
    await b.run(['--config', cfg, 'status', '--json'], {json: (v: any) => v.config_path === cfg});
    const broken = b.write('broken.toml', 'not = [toml\n');
    await b.run(['--config', broken, 'doctor'], {code: 1, out: /FAIL\] Config/});
  },
};

const doctor: Scenario = {
  name: 'doctor',
  run: async (b) => {
    const db = b.path('s.db');
    await b.run(['state', 'seed', '--state', db]);
    const url = await serveHttp(b, (_q, _b, res) => reply(res, 200, {ok: true, ready: true, head_seq: 8, version: '0'}));
    await b.run(['doctor', '--state', db, '--url', url, '--timeout-ms', '3000'], {out: /PASS\] Store[\s\S]*PASS\] HTTP/});
    await b.run(['doctor', '--state', db, '--url', url, '--pkg', 'claude', '--json'], {json: (v: any) => v.schema === 'imp.doctor@v1' && v.ok});
    await b.run(['doctor', '--state', db, '--url', url, '--data-dir', b.path('dd'), '--json'], {json: (v: any) => v.ok});
    await b.run(['doctor', '--state', db, '--url', url, '--strict'], {code: 1, counts: true, out: /WARN/});
    await b.run(['doctor'], {code: 1, out: /FAIL\] Store/});
  },
};

const secrets: Scenario = {
  name: 'secrets',
  run: async (b) => {
    const set = (args: string[]): Promise<RunResult> => b.run(['secret', 'set', ...args], {stdin: `${b.secret}\n`});
    await set(['MAP_KEY', '--global', '--stdin']);
    await set(['MAP_KEY', '--pkg', 'demo', '--stdin', '--json']);
    await b.run(['secret', 'set', 'MAP_KEY', '--pkg', 'other', '--grant', '--yes'], {out: /MAP_KEY/});
    await b.run(['secret', 'list'], {out: /MAP_KEY[\s\S]*other/});
    await b.run(['secret', 'list', '--pkg', 'demo', '--json'], {json: (v) => JSON.stringify(v).includes('demo')});
    await b.run(['secret', 'delete', 'MAP_KEY', '--pkg', 'demo']);
    await b.run(['secret', 'delete', 'MAP_KEY', '--global']);
    await b.run(['secret', 'list', '--json'], {check: (r) => !r.out.includes('"MAP_KEY"')});
    await b.run(['secret', 'set', 'bad-name', '--global', '--stdin'], {code: 1, stdin: 'x', err: /bad-name|[Kk]ey/});
  },
};

const packages: Scenario = {
  name: 'packages',
  run: async (b) => {
    const dir = b.path('demo');
    await b.run(['pkg', 'init', 'demo', '--slots', 'tool,ui', '--namespace', 'demo', '--ui-tier', 'spec', '--dir', dir], {out: /demo/});
    await b.run(['pkg', 'check', dir, '--ring', 'ring2', '--strict'], {out: /OK demo/});
    await b.run(['pkg', 'codegen', dir], {out: /types\.gen/});
    await b.run(['pkg', 'codegen', dir, '--check']);
    await b.run(['pkg', 'codegen', dir, '--out', b.path('types.d.ts')], {check: () => existsSync(b.path('types.d.ts'))});
    await b.run(['pkg', 'codegen', dir, '--check', '--out', b.path('missing.d.ts')], {code: 1, err: /stale/i});

    const tgz = b.path('demo.tar.gz');
    const pack = await b.run(
      ['pkg', 'pack', dir, '--out', tgz, '--target', 'any', '--include-tests', '--reproducible', '--json'],
      {json: (v) => !!v.package_sha256},
    );
    const sum = (pack.json?.package_sha256 ?? '') as string;
    const first = readFileSync(tgz);
    await b.run(['pkg', 'pack', dir, '-o', tgz, '--include-tests', '--reproducible'], {check: () => first.equals(readFileSync(tgz)) || 'archives differ'});

    await b.run(['pkg', 'install', tgz, '--yes', '--dry-run'], {out: /dry.run|would/i});
    await b.run(['pkg', 'list', '--json'], {check: (r) => !/"name": "demo"/.test(r.out) || '--dry-run installed the package'});
    await b.run(['pkg', 'install', tgz, '--yes', '--sha256', sum], {out: /Installed demo/});
    await b.run(['pkg', 'install', tgz, '--yes', '--force', '--sha256', '0'.repeat(64)], {code: 1, err: /sha256/i});
    await b.run(['pkg', 'list'], {out: /^demo /m});
    await b.run(['pkg', 'list', '--slots', '--json'], {json: (v) => JSON.stringify(v).includes('tool/')});
    await b.run(['pkg', 'list', '--providers', '--json'], {json: (v) => !!v});
    await b.run(['status', '--pkg', 'demo', '--json'], {json: (v: any) => v.packages.length === 1});
    await b.run(['status', 'demo', '--json'], {json: (v: any) => v.packages.length === 1});
    await b.run(['pkg', 'check', '--lock', '--all'], {out: /VERIFIED demo/});
    await b.run(['pkg', 'codegen', '--all', '--json'], {json: (v) => JSON.stringify(v).includes('demo')});

    await b.run(['pkg', 'disable', 'demo', '--dry-run', '--yes'], {out: /dry.run|would/i});
    await b.run(['pkg', 'list'], {out: /^demo .*\(enabled/m});
    await b.run(['pkg', 'disable', 'demo', '--yes', '--cascade', '--force'], {out: /Disabled demo/});
    await b.run(['pkg', 'list'], {out: /^demo .*\(disabled/m});
    await b.run(['pkg', 'enable', 'demo', '--dry-run', '--yes'], {out: /dry.run|would/i});
    await b.run(['pkg', 'enable', 'demo', '--yes', '--cascade', '--force'], {out: /Enabled demo/});

    await b.run(['pkg', 'uninstall', 'demo', '--yes', '--dry-run'], {out: /dry.run|would/i});
    await b.run(['pkg', 'list'], {out: /^demo /m});
    for (const args of [['install', tgz], ['uninstall', 'demo']]) {
      await b.run(['pkg', ...args, '--yes', '--state-url', 'http://127.0.0.1:1'], {code: 1, err: /--state-url was removed because/});
    }
    await b.run(['pkg', 'uninstall', 'demo', '--yes', '--cascade', '--force', '--keep-policy-readonly'], {out: /Uninstalled demo/});
    await b.run(['pkg', 'uninstall', 'demo', '--yes', '--if-present'], {out: /not installed/});
    await b.run(['pkg', 'uninstall', 'demo', '--yes'], {code: 1, err: /not.installed/i});

    await b.run(['pkg', 'install', dir, '--yes', '--local', '--no-deps', '--slots', 'tool/default'], {out: /ring3a/});
    await b.run(['pkg', 'install', dir, '--yes', '--link', '--force', '--with', 'demo'], {out: /demo/});
    const fs = b.path('fs');
    await b.run(['pkg', 'init', 'fs', '--slots', 'tool', '--dir', fs], {code: 1, err: /E_PKG_RESERVED_NAME/});
    const fsx = b.path('fsx');
    await b.run(['pkg', 'init', 'fsx', '--slots', 'tool', '--dir', fsx]);
    for (const f of readdirSync(fsx, {recursive: true, withFileTypes: true})) {
      if (!f.isFile()) continue;
      const from = join(f.parentPath, f.name);
      b.write(join('fs', relative(fsx, from)), readFileSync(from, 'utf8').replaceAll('fsx', 'fs'), 0o644);
    }
    await b.run(['pkg', 'install', fs, '--yes'], {code: 1, err: /builtin/i});
    await b.run(['pkg', 'install', fs, '--yes', '--replace-builtin'], {out: /fs/});
    await b.run(['pkg', 'list', '--json'], {json: (v: any) => v.packages.some((p: any) => p.name === 'fs' && !p.builtin)});
  },
};

const GREETER = `name = "greeter"
version = "0.1.0"
rpc_version = 1
cmd = ["sh", "run.sh"]
handshake = true
handshake_timeout_ms = 5000

[capabilities]
allow = ["tools"]

[[tools]]
name = "hello"
description = "Return a greeting."
door = "two_way"

[tools.parameters]
type = "object"
additionalProperties = false

[tools.parameters.properties.name]
type = "string"
`;

const GREETER_SH = `#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\\([0-9][0-9]*\\).*/\\1/p')
  [ -n "$id" ] || continue
  case "$line" in
    *'"plugin/hello"'*) r='{"rpc_version":1}' ;;
    *'"tools/list"'*) r='{"tools":[{"name":"hello","description":"Return a greeting.","door":"two_way","parameters":{"type":"object","additionalProperties":false,"properties":{"name":{"type":"string"}}}}]}' ;;
    *'"tools/call"'*) r='{"text":"Hello!"}' ;;
    *) r='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\\n' "$id" "$r"
done
`;

const packageDev: Scenario = {
  name: 'package-dev',
  run: async (b) => {
    const g = b.path('greeter');
    b.write('greeter/plugin.toml', GREETER, 0o644);
    b.write('greeter/run.sh', GREETER_SH, 0o755);
    const cfg = b.write('c.toml', `[plugins]\npaths = ["${g}"]\n`);
    await b.run(['pkg', 'test', g, 'hello', '{"name":"map"}'], {out: /Hello!/});
    await b.run(['pkg', 'test', g, 'nope'], {code: 1, err: /available: hello/});
    await b.run(['pkg', 'schema'], {json: (v: any) => v.rpc_version === 1});
    await b.run(['pkg', 'check', g, '--live', '--scope', 'agent', '--json'], {json: (v: any) => v.ok === true});
    for (const [verb, on] of [['disable', false], ['enable', true]] as const) {
      await b.run(['--config', cfg, 'pkg', verb, 'greeter', '--scope', 'agent', '--yes', '--json'], {json: (v: any) => v.enabled === on || `enabled is ${String(v.enabled)}`});
    }
    await b.run(['--config', cfg, 'pkg', 'check', '--all', '--json'], {json: (v: any) => v.ok === true});

    b.write('greeter/plugin.toml', GREETER.replace('Return a greeting.', 'Old text.'), 0o644);
    await b.run(['pkg', 'check', g, '--live'], {code: 1});
    await b.run(['pkg', 'sync-manifest', g], {check: () => readFileSync(join(g, 'plugin.toml'), 'utf8').includes('Return a greeting.')});
    await b.run(['--config', cfg, 'pkg', 'sync-manifest', '--all', '--json'], {json: (v: any) => v.plugins.length === 1});

    await b.run(['--config', cfg, 'pkg', 'compat', '--all', '--live', '--json'], {json: (v: any) => v.ok === true && v.plugins_checked === 1});
    b.write('greeter/plugin.toml', GREETER.replace('rpc_version = 1\n', ''), 0o644);
    await b.run(['pkg', 'compat', g, '--emit-patch', b.path('patches'), '--emit-issues', b.path('issues')], {
      code: 1,
      counts: true,
      check: () => readdirSync(b.path('patches')).length === 1 && readdirSync(b.path('issues')).length === 2,
    });
    await b.run(['pkg', 'compat', g, '--apply'], {
      code: 1,
      counts: true,
      check: () => /^rpc_version = 1$/m.test(readFileSync(join(g, 'plugin.toml'), 'utf8')),
    });
    const base = join(b.repoRoot, 'core', 'tests', 'rpc_schema_v1.json');
    await b.run(['pkg', 'compat', g, '--baseline-schema', base], {out: /greeter|ok/i});

    // `pkg setup`: declared tool install, credential check, and uninstall.
    const marker = b.path('installed');
    b.write('tool.sh', `#!/bin/sh\ncase "$1" in\n  install) printf '#!/bin/sh\\necho "MapTool 9.0.0"\\n' > '${join(b.bin, 'map-tool')}'; chmod 755 '${join(b.bin, 'map-tool')}' ;;\n  uninstall) mv '${join(b.bin, 'map-tool')}' '${b.path('removed')}' ;;\nesac\necho "$1" >> '${marker}'\n`, 0o755);
    b.write('probe.sh', `#!/bin/sh\necho '{"loggedIn":true}'\n`, 0o755);
    const os = process.platform === 'darwin' ? 'macos' : 'linux';
    b.write(
      'tooled/plugin.toml',
      `name = "tooled"
version = "0.1.0"
default_enabled = false

[setup]
docs_url = "https://docs.example.com/tooled"
last_verified = "2026-12-24"
update_instructions = "Rotate the key."

[[setup.requires_binaries]]
name = "Map Tool"
binary = "map-tool"
min_version = "1.0.0"
version_args = ["--version"]
identity_match = "MapTool"

[[setup.requires_binaries.install.${os}]]
id = "pkg"
label = "Install"
cmd = ["${b.path('tool.sh')}", "install"]

[[setup.requires_binaries.uninstall.${os}]]
id = "pkg"
label = "Uninstall"
cmd = ["${b.path('tool.sh')}", "uninstall"]

[setup.auth]
label = "Map Tool"
probe_cmd = ["${b.path('probe.sh')}"]
probe_format = "json"
ok_json_path = "loggedIn"
login_cmd = ["map-tool", "login"]
satisfies_secrets = ["TOOLED_KEY"]

[[setup.secrets]]
key = "TOOLED_KEY"
optional = true
help_url = "https://console.example.com/keys"
`,
      0o644,
    );
    const c2 = b.write('c2.toml', `[plugins]\npaths = ["${b.path('tooled')}"]\n`);
    const setup = (args: string[], e = {}): Promise<RunResult> => b.run(['--config', c2, 'pkg', 'setup', 'tooled', ...args], e);
    await setup([], {out: /docs\.example\.com/});
    await setup(['--install', 'map-tool', '--recipe', 'pkg', '--dry-run'], {check: () => !existsSync(marker) || '--dry-run ran the installer'});
    await setup(['--install', 'map-tool', '--recipe', 'pkg', '--yes'], {check: () => existsSync(join(b.bin, 'map-tool'))});
    await setup(['--verify', '--json'], {json: (v: any) => v.status === 'verified'});
    // The key has no live check declared, which `--key` must say rather than pass.
    await setup(['--verify', '--key', 'TOOLED_KEY', '--json'], {code: 1, counts: true, json: (v: any) => v.status === 'unsupported' && v.secret_key === 'TOOLED_KEY'});
    await setup(['--uninstall', 'map-tool', '--yes', '--force'], {check: () => !existsSync(join(b.bin, 'map-tool'))});
  },
};

const automations: Scenario = {
  name: 'automations',
  run: async (b) => {
    const db = b.path('a.db');
    const rule = b.write('rule.json', JSON.stringify({
      id: 'r1',
      title: 'Rule one',
      source: {kind: 'manual'},
      when: {kind: 'program', code: "return { fire: input.go === true, reason: 'cli' };"},
      do: {kind: 'program', code: 'return { ran: input.event.n * 2 };'},
    }));
    const patch = b.write('patch.json', '{"title":"Rule two"}');
    const a = (args: string[], e = {}): Promise<RunResult> => b.run(['automation', ...args, '--state', db], e);
    const made = await a(['create', '--file', rule, '--json'], {json: (v: any) => v.automation.id === 'r1'});
    const ver = String(made.json?.version ?? 0);
    await a(['update', 'r1', '--file', patch, '--expected-version', ver, '--json'], {json: (v: any) => v.automation.title === 'Rule two'});
    await a(['update', 'r1', '--file', patch, '--expected-version', ver], {code: 1, err: /version|conflict/i});
    const version = async (): Promise<string> => String((await a(['get', 'r1', '--json'])).json?.version ?? 0);
    await a(['pause', 'r1', '--expected-version', await version(), '--json'], {json: (v: any) => v.automation.enabled === false});
    await a(['list', '--status', 'paused', '--json'], {json: (v: any) => v.items.length === 1});
    await a(['resume', 'r1', '--expected-version', await version(), '--json'], {json: (v: any) => v.automation.enabled === true});
    await a(['run-now', 'r1', '--event', '{"go":true,"n":21}', '--json'], {json: (v: any) => v.run.do_output.ran === 42});
    await a(['run-now', 'r1', '--event', '{"go":false,"n":5}', '--skip-when', '--json'], {json: (v: any) => v.run.do_output.ran === 10});
    await a(['get', 'r1', '--runs', '5', '--json'], {json: (v: any) => v.runs.length === 2});
    await a(['runs', 'r1', '--limit', '1', '--json'], {json: (v: any) => (v.items ?? v.runs).length === 1});
    b.write('rule2.json', JSON.stringify({...JSON.parse(readFileSync(rule, 'utf8')), id: 'r2', title: 'Other'}));
    await a(['create', '--file', b.path('rule2.json')], {out: /r2/});
    const page = await a(['list', '--limit', '1', '--json'], {json: (v: any) => v.items.length === 1 && !!v.next_cursor});
    await a(['list', '--limit', '1', '--cursor', String(page.json?.next_cursor), '--json'], {
      json: (v: any) => v.items.length === 1 && v.items[0].node_id !== page.json.items[0].node_id,
    });
    await a(['list', '--source', 'manual', '--query', 'two', '--json'], {json: (v: any) => v.items.length === 1});
    await a(['list', '--tenant', 'elsewhere', '--principal', 'human:map', '--json'], {json: (v: any) => v.items.length === 0});
    await a(['list'], {out: /r1[\s\S]*r2|r2[\s\S]*r1/});
    await a(['delete', 'r1', '--expected-version', await version(), '--yes', '--json'], {json: (v: any) => v.deleted === true});

    const sock = b.path('a.sock');
    await b.start(['state', '--listen', sock, '--state', db], {file: sock});
    await b.run(['automation', '--socket', sock, 'list', '--state', db, '--json'], {json: (v: any) => v.items.length === 1});
  },
};

const inspect: Scenario = {
  name: 'inspect',
  run: async (b) => {
    const db = b.path('s.db');
    await b.run(['state', 'seed', '--state', db]);
    const i = (args: string[], e = {}): Promise<RunResult> => b.run(['inspect', ...args], e);
    await i([], {out: /plugins:/});
    await i(['cli'], {out: /imp inspect \(hidden\)/});
    await i(['cli', '--json'], {json: (v: any) => v.commands.length > 100});
    await i(['plugins', 'fs'], {out: /fs/});
    await i(['plugins', '--live', '--json'], {json: (v: any) => !!v});
    await i(['hooks', 'tool.call'], {out: /tool\.call/});
    await i(['tools', 'read_file', '--schema'], {out: /read_file/});
    await i(['methods', 'tools/call', '--schema'], {out: /tools\/call/});
    await i(['config', 'store', '--state', db], {out: /s\.db/});
    await i(['config', 'model', '--model', 'map-model', '--json'], {json: (v: any) => JSON.stringify(v).includes('map-model')});
    await i(['config', '--role', 'reviewer', '--context-tokens', '12345', '--principal', 'human:map', '--json'], {
      json: (v: any) => ['reviewer', '12345', 'human:map'].filter((x) => !JSON.stringify(v).includes(x)).map((x) => `missing ${x}`)[0] ?? true,
    });
    const rc = b.write('rc.sh', 'export MAP=1\n');
    await i(['config', '--bashrc', rc, '--states', `extra=${b.path('x.db')}`, '--json'], {
      json: (v: any) => ['rc.sh', 'x.db'].filter((x) => !JSON.stringify(v).includes(x)).map((x) => `missing ${x}`)[0] ?? true,
    });
    await i(['stack'], {out: /stack/i});
    b.write('layer/plugins/extra/plugin.toml', 'name = "extra"\nversion = "0.1.0"\n', 0o644);
    const cfg = b.write('stack.toml', `[[stack]]\nlabel = "mine"\npath = "${b.path('layer')}"\n`);
    await b.run(['--config', cfg, 'inspect', 'stack', '--stack', 'mine', '--json'], {json: (v: any) => JSON.stringify(v).includes('mine')});
    await i(['graph', '--format', 'mermaid', '--scope', 'agent'], {out: /graph|flowchart/});
    await i(['graph', '--check'], {out: /errors=0/});
    await i(['graph', '--check', '--toggle', 'loop_breaker=off'], {code: 1, counts: true, out: /FAIL:1/});
    await i(['arch', '--root', b.repoRoot, '--check', '--ratchet', join(b.repoRoot, 'tools/verify/arch_ratchet.toml')], {out: /arch/});
    await i(['arch', '--root', b.repoRoot, '--with-stack', '--json'], {json: (v: any) => !!v.status});
    await i(['graph-schema', '--backfill', '--check', '--state', db], {out: /clean=true/});
    const tables = await i(['tables', '--state', db, '--json'], {json: (v: any) => !!v});
    const table = /"name":\s*"(\w+)"/.exec(tables.out)?.[1] ?? 'no table listed';
    await i(['tables', table, '--state', db], {out: new RegExp(table)});
    await i(['tables', 'no_such_table'], {code: 1, err: /not found/});
    await i(['trace', '--state', db, '--limit', '2', '--since-seq', '1', '--kind', '*'], {out: /trace/i});
    await i(['rpc', 'tools/call', '{"name":"read_file","args":{"file_path":"x"}}'], {out: /OK|valid/i});
    await i(['rpc', 'store/read', '{"read":{"Node":{"id":"policy:rbac"}}}', '--simulate-read', '--state', db], {out: /OK|valid/i});
    await i(['tool', 'read_file', '{"file_path":"x"}'], {out: /OK|VALID/});
    await i(['tool', 'read_file', '{"nope":1}'], {code: 1, out: /INVALID/});
    await i(['commit', '--empty', '--ops', '[]', '--preconditions', '[]', '--reads', '[]'], {out: /OK/});
    await i(['commit', '--state', db, '--request', '{"ops":[]}', '--json'], {json: (v: any) => !!v});
    const ratchet = join(b.repoRoot, 'tools/verify/efficiency_ratchet.toml');
    await i(['efficiency', '--state', db, '--window-hours', '12', '--min-samples', '1', '--min-task-samples', '1', '--now-ms', '1798900000000', '--ratchet', ratchet, '--check'], {
      out: /status/,
    });
  },
};

const scopes: Scenario = {
  name: 'scopes',
  run: async (b) => {
    const db = b.path('s.db');
    const key = 'ab'.repeat(32);
    const extra = b.write('extra.json', JSON.stringify({
      'policy:node_rules': {rules: [{selector: {kinds: ['task']}, forbid_regex_fields: {fields: ['summary'], patterns: ['MAP_FORBIDDEN']}}]},
    }));
    await b.run(['state', 'seed', '--dry-run', '--json'], {json: (v: any) => v.dry_run && v.created === 8});
    await b.run(['state', 'seed', '--state', db, '--profile', 'oss', '--backend', 'sqlite', '--owner', 'human:owner'], {out: /created=8/});
    await b.run(['state', 'seed', '--state', db], {out: /unchanged=8/});
    await b.run(['state', 'seed', '--state', b.path('x.db'), '--extra-policy-file', extra, '--json'], {json: (v) => JSON.stringify(v).includes('policy:')});

    const s = (args: string[], e = {}): Promise<RunResult> => b.run(['state', 'scope', ...args, '--state', db], e);
    await s(['create', 'proj', '--owner', 'human:owner'], {out: /proj/});
    await s(['show', 'proj', '--json'], {json: (v: any) => JSON.stringify(v).includes('"epoch":1')});
    await s(['bump-epoch', 'proj', '--json'], {json: (v: any) => JSON.stringify(v).includes('"epoch":2')});
    await s(['set-policy', 'proj', 'shell', '--policy', '{"allow":["ls"]}']);
    await s(['get-policy', 'proj', 'shell', '--json'], {json: (v: any) => JSON.stringify(v).includes('"ls"')});
    const mint = ['mint', '--actor', 'agent:map', '--read', 'proj', '--write', 'proj', '--ttl-secs', '60'];
    await s([...mint, '--secret-env', 'MAP_SIGN'], {env: {MAP_SIGN: key}, out: /st1\./});
    await s([...mint, '--secret-file', b.write('sign.key', key)], {out: /st1\./});
    await s(['show', 'missing'], {code: 1, err: /not found/});
  },
};

/** Starts an HTTP State server with an owner and a peer token. */
async function stateServer(b: Box, extra: readonly string[] = [], name = 'srv.db'): Promise<{url: string; db: string; env: Record<string, string>}> {
  const port = await freePort();
  const db = b.path(name);
  const auth = b.write(
    'auth.toml',
    `instance_id = "map"\n\n[[tokens]]\nprincipal = "human:alice"\nscope = "owner"\ntoken_env = "OWNER_TOK"\n\n` +
      `[[tokens]]\nprincipal = "agent:map"\nscope = "peer"\ntoken_env = "PEER_TOK"\n`,
  );
  const env = {OWNER_TOK: 'map-owner-token-0123456789', PEER_TOK: 'map-peer-token-0123456789'};
  await b.run(['state', 'seed', '--state', db, '--owner', 'human:alice']);
  const url = `http://127.0.0.1:${port}`;
  await b.start(['state', '--http', `127.0.0.1:${port}`, '--state', db, '--backend', 'sqlite', '--auth-config', auth, '--cors-origin', 'https://app.example.com', ...extra], {
    url: `${url}/readyz`,
  }, {env});
  return {url, db, env};
}

const stateHttp: Scenario = {
  name: 'state-http',
  run: async (b) => {
    const {url, env} = await stateServer(b);
    const res = await fetch(`${url}/readyz`, {headers: {origin: 'https://app.example.com'}});
    b.check('--cors-origin is honoured', res.headers.get('access-control-allow-origin') === 'https://app.example.com');
    await b.run(['state', 'seed', '--url', url, '--auth-token-env', 'OWNER_TOK'], {env, out: /created=8|unchanged/});
    const scope = ['state', 'scope', '--url', url, '--auth-token-env', 'OWNER_TOK'];
    await b.run([...scope, 'create', 'remote'], {env, out: /remote/});
    await b.run([...scope, '--allow-insecure-http', 'show', 'remote'], {env, out: /remote/});

    await b.run([...scope, 'set-policy', 'remote', 'shell', '--policy', '{"allow":["ls"]}'], {env});

    const agent = ['agent', '--once', '--state-url', url, '--state-token-env', 'PEER_TOK'];
    await b.run(agent, {env, out: /agent:map/});
    await b.run([...agent, '--allow-insecure-http', '--allow-insecure-tls', '--role', 'worker', '--json'], {env, out: /agent:map/});

    // A single token given by environment variable, bound to --principal.
    const port = await freePort();
    const one = `http://127.0.0.1:${port}`;
    await b.start(['state', '--http', `127.0.0.1:${port}`, '--state', b.path('one.db'), '--auth-token-env', 'OWNER_TOK', '--principal', 'human:solo'], {url: `${one}/readyz`}, {env});
    await b.run(['agent', '--once', '--state-url', one, '--state-token-env', 'OWNER_TOK'], {env, out: /human:solo|solo/});
  },
};

const stateSocket: Scenario = {
  name: 'state-socket',
  run: async (b) => {
    const sock = b.path('s.sock');
    await b.start(['state', '--listen', sock, '--backend', 'memory'], {file: sock});
    const ask = '{"jsonrpc":"2.0","id":1,"method":"store/head","params":{}}\n';
    await b.run(['state', '--backend', 'memory'], {stdin: ask, out: /"id":1/});
    await b.run(['state', '--state', b.path('f.db'), '--listen', sock, '--http', '127.0.0.1:0'], {code: 1, err: /--listen/});
  },
};

const mirror: Scenario = {
  name: 'state-mirror',
  run: async (b) => {
    const bin = storeBin(b);
    const [src, dst] = [b.path('src.db'), b.path('dst.db')];
    await b.run(['state', 'seed', '--state', src]);
    const m = (args: string[], e = {}): Promise<RunResult> => b.run(['state', 'mirror', ...args], e);
    const pair = ['--from', src, '--to', dst, '--mirror-id', 'm1', '--sqlite-store-bin', bin];
    await m([...pair, '--dry-run', '--json'], {json: (v: any) => !!v, check: () => !existsSync(dst) || '--dry-run created the target'});
    await m([...pair, '--once', '--batch-size', '100', '--include-blobs'], {out: /m1/, check: () => existsSync(dst)});
    await m(['--status', '--mirror-id', 'm1', '--verify-digest', '--json'], {json: (v: any) => v.phase === 'caught_up' && !!v.parity});
    await m(['--from', src, '--to', b.path('red.db'), '--once', '--no-blobs', '--redact-secrets', '--sqlite-store-bin', bin, '--data-dir', b.path('dd')], {
      check: () => existsSync(b.path('dd/run')),
    });
    await m([...pair, '--once', '--reset-target', '--yes'], {out: /m1/});
    const env = (n: string, k: string, v: string): string => b.write(n, `${k}=${v}\n`);
    await m(['--from', src, '--from-env-file', env('from.env', 'IMP_MIRROR_FROM_URL', src), '--to', b.path('env.db'), '--to-env-file', env('to.env', 'IMP_MIRROR_TO_URL', b.path('env.db')), '--once', '--sqlite-store-bin', bin], {
      check: () => existsSync(b.path('env.db')),
    });
    const follow = await b.start(['state', 'mirror', ...pair, '--follow', '--poll-ms', '200', '--data-dir', b.path('fd')], {file: b.path('fd/run/mirror_state.json')});
    await m(['--stop', '--mirror-id', 'm1', '--data-dir', b.path('fd')], {out: /m1|stop/i});
    for (let i = 0; i < 200 && follow.proc.exitCode === null; i += 1) await new Promise((r) => setTimeout(r, 50));
    b.check('--stop ends the following mirror', follow.proc.exitCode !== null);

    const g = (args: string[], e = {}): Promise<RunResult> => b.run(['state', 'migrate', ...args], e);
    await g(['--cutover', '--mirror-id', 'm1', '--from', src, '--to', dst, '--sqlite-store-bin', bin, '--dry-run', '--json'], {json: (v: any) => v.eligible === true});
    await g(['--cutover', '--mirror-id', 'm1', '--from', src, '--to', dst, '--sqlite-store-bin', bin, '--secrets', 'transfer', '--secret-keys', 'MAP_KEY', '--include-provider-auth', 'grok', '--yes', '--json'], {
      code: 3,
      json: (v: any) => v.code === 'E_SECRET_TRANSFER_UNAVAILABLE',
    });
    for (const mode of ['source-resume', 'freeze-reverse', 'snapshot', 'auto']) {
      const from = b.path(`${mode}-a.db`);
      const ends = ['--from', from, '--to', b.path(`${mode}-b.db`), '--mirror-id', mode, '--sqlite-store-bin', bin];
      const manifest = join(b.path(`bk-${mode}`), 'manifest.json');
      await b.run(['state', 'seed', '--state', from]);
      await m([...ends, '--once']);
      await g(
        ['--cutover', ...ends, '--backup-dir', b.path(`bk-${mode}`), '--drain-timeout-secs', '5', '--max-preflight-lag-events', '0', '--batch-size', '200',
          '--secrets', 'skip', '--yes', '--json'],
        {json: (v: any) => v.ok === true, check: () => existsSync(manifest)},
      );
      await g(['--rollback', '--manifest', manifest, '--mode', mode, '--sqlite-store-bin', bin, '--yes', '--json'], {json: (v: any) => v.ok === true});
    }
  },
};

const backup: Scenario = {
  name: 'state-backup',
  run: async (b) => {
    const db = b.path('s.db');
    await b.run(['state', 'seed', '--state', db]);
    await b.run(['state', 'backup', '--source', db, '--out-dir', b.path('bk'), '--keep', '2'], {check: () => existsSync(b.path('bk/store.db.bak'))});
    await b.run(['state', 'backup', '--backend', 'sqlite', '--source', db, '--data-dir', b.path('dd'), '--json'], {
      json: (v: any) => v.ok && JSON.stringify(v).includes('dd'),
    });
    await b.run(['state', 'backup', '--source', db, '--dry-run', '--out-dir', b.path('no'), '--json'], {json: (v: any) => v.dry_run, check: () => !existsSync(b.path('no'))});
  },
};

/** Directory holding initdb/postgres/pg_dump, if PostgreSQL is installed. */
function pgBinDir(): string | undefined {
  const dirs = ['/usr/lib/postgresql', '/opt/homebrew/opt', '/usr/local/opt'].flatMap((d) =>
    existsSync(d) ? readdirSync(d).sort().reverse().map((v) => join(d, v, 'bin')) : [],
  );
  return dirs.find((d) => existsSync(join(d, 'initdb')) && existsSync(join(d, 'pg_dump')));
}

const postgres: Scenario = {
  name: 'state-postgres',
  skip: () => (pgBinDir() ? undefined : 'PostgreSQL is not installed (needs initdb and pg_dump)'),
  run: async (b) => {
    const pg = pgBinDir()!;
    const port = await freePort();
    const data = b.path('pg');
    mkdirSync(data, {mode: 0o700});
    // PostgreSQL refuses to run as root, which is the usual user in containers.
    const asUser = (cmd: string): void => {
      const root = process.getuid?.() === 0;
      if (root) spawnSync('chmod', ['755', b.dir, b.work]);
      if (root) spawnSync('chown', ['-R', 'nobody', data]);
      const [file, args] = root ? ['su', ['nobody', '-s', '/bin/sh', '-c', cmd]] : ['/bin/sh', ['-c', cmd]];
      execFileSync(file as string, args as string[], {stdio: 'pipe', cwd: '/'});
    };
    asUser(`'${pg}/initdb' -D '${data}' -U map -A trust --no-sync`);
    asUser(`'${pg}/pg_ctl' -D '${data}' -w -o "-p ${port} -k '${data}' -c listen_addresses=127.0.0.1 -c wal_level=logical" -l '${data}/log' start`);
    b.defer(() => asUser(`'${pg}/pg_ctl' -D '${data}' -m immediate stop`));
    const url = `postgres://map@127.0.0.1:${port}/postgres`;
    const env = {IMP_POSTGRES_ALLOW_INSECURE: '1'};
    await b.run(['state', 'seed', '--backend', 'postgres', '--database-url', url, '--scope', 'default', '--json'], {env, json: (v: any) => v.created === 8});
    const urlFile = b.write('pg.url', `${url}\n`);
    await b.run(['state', 'seed', '--database-url-file', urlFile, '--json'], {env, json: (v: any) => v.unchanged === 8});
    const ask = '{"jsonrpc":"2.0","id":1,"method":"store/head","params":{}}\n';
    await b.run(['state', '--backend', 'postgres', '--database-url-file', urlFile], {env, stdin: ask, out: /"id":1/});
    const http = await freePort();
    await b.start(
      ['state', '--backend', 'postgres', '--database-url', url, '--scope', 'default', '--http', `127.0.0.1:${http}`, '--auth-token-env', 'TOK'],
      {url: `http://127.0.0.1:${http}/readyz`},
      {env: {...env, TOK: 'map-owner-token-0123456789'}},
    );
    const envFile = b.write('pg.env', `IMP_POSTGRES_URL=${url}\nIMP_POSTGRES_DIRECT_URL=${url}\n`);
    const pw = b.write('pw', 'unused-password');
    await b.run(['agent', '--once', '--name', 'map', '--state-url', url, '--state-password-file', pw, '--allow-insecure-tls'], {env, out: /postgres/});
    await b.run(['agent', 'mcp', '--stdio', '--name', 'map', '--endpoint', url, '--state-password-file', pw], {env, stdin: MCP_HELLO, out: /"id":1/});
    await b.run(['state', 'backup', '--backend', 'postgres', '--env-file', envFile, '--pg-bin-dir', pg, '--out-dir', b.path('bk'), '--expected-schema', 'public', '--keep', '1', '--json'], {
      env,
      json: (v: any) => v.ok !== false,
      check: () => readdirSync(b.path('bk')).length > 0,
    });
    const src = b.path('src.db');
    await b.run(['state', 'seed', '--state', src]);
    await b.run(['state', 'mirror', '--from', src, '--to', url, '--to-env-file', b.write('to.env', `IMP_POSTGRES_URL=${url}\n`), '--scope', 'mirrored', '--schema', 'public', '--mirror-id', 'pg', '--once'], {
      env,
      out: /pg/,
    });
    await b.run(
      ['state', 'migrate', '--cutover', '--mirror-id', 'pg', '--from', src, '--to', url, '--to-env-file', b.path('to.env'), '--from-env-file', b.write('from.env', `IMP_MIRROR_FROM_URL=${src}\n`),
        '--scope', 'mirrored', '--schema', 'public', '--pg-bin-dir', pg, '--data-dir', join(b.state, 'impromptu'), '--readyz-url', `http://127.0.0.1:${http}`, '--dry-run', '--json'],
      {env, json: (v: any) => v.dry_run},
    );
  },
};

const MCP_HELLO = `${JSON.stringify({
  jsonrpc: '2.0',
  id: 1,
  method: 'initialize',
  params: {protocolVersion: '2025-03-26', capabilities: {}, clientInfo: {name: 'map', version: '1'}},
})}\n`;

const agentLocal: Scenario = {
  name: 'agent',
  run: async (b) => {
    const db = b.path('s.db');
    const a = (args: string[], e = {}): Promise<RunResult> => b.run(['agent', '--once', '--name', 'map', ...args], e);
    await b.run(['state', 'seed', '--state', db, '--owner', 'human:owner']);
    await a(['--state-url', db, '--role', 'reviewer', '--principal', 'agent:map'], {out: /agent 'map'/});
    await a(['--state', db], {out: /agent 'map'/});
    await a(['--state-url-file', b.write('s.url', `sqlite://${db}`)], {out: /sqlite/});
    const wrong = await a(['--state-url', db, '--state-uid', 'f'.repeat(32)], {code: 1, err: /uid/i});
    const uid = wrong.err.match(/[0-9a-f]{32}/g)?.find((u) => u !== 'f'.repeat(32)) ?? 'not printed';
    await a(['--state-url', db, '--state-uid', uid], {out: /agent 'map'/});
    const cfg = b.write('states.toml', `[primary]\nurl = "sqlite://${db}"\n\n[secondary.other]\nurl = "sqlite://${b.path('o.db')}"\n`);
    await a(['--states-config', cfg], {out: /other/});

    const srv = await stateServer(b);
    await a(['--state-url', db, '--secondary-state', `team=${srv.url}`, '--secondary-token-env', 'team=PEER_TOK'], {env: srv.env, out: /team/});
    const remote = ['state', 'scope', '--url', srv.url, '--auth-token-env', 'OWNER_TOK'];
    await b.run([...remote, 'create', 'proj'], {env: srv.env, out: /proj/});
    const tok = await b.run([...remote, 'mint', '--actor', 'agent:map', '--read', 'proj', '--write', 'proj', '--json'], {env: srv.env, out: /st1\./});
    const st = /st1\.[\w.-]+/.exec(tok.out)?.[0] ?? '';
    await a(['--state-url', srv.url, '--state-token-env', 'PEER_TOK', '--scope-id', 'proj', '--scope-token-env', 'ST'], {env: {...srv.env, ST: st}, out: /agent 'map'/});
    await b.start(['agent', '--keep-alive', '--name', 'map', '--state-url', db], {text: /agent 'map'/});
    await b.run(['agent', '--service', '--dry-run', '--name', 'map', '--state-url', db, '--json'], {json: (v: any) => v.dry_run && v.unit_content.includes('agent')});
  },
};

const mcp: Scenario = {
  name: 'mcp',
  run: async (b) => {
    const db = b.path('s.db');
    await b.run(['state', 'seed', '--state', db]);
    const reg = b.path('agents.toml');
    const conf = (args: string[], e = {}): Promise<RunResult> => b.run(['agent', 'mcp', 'config', '--name', 'ext', ...args], e);
    await conf(['--tokens-file', reg, '--display-name', 'Ext', '--url', 'https://mcp.example.com/mcp'], {out: /mcp\.example\.com/});
    await conf(['--tokens-file', reg], {code: 1, err: /rotate/});
    const port = await freePort();
    const minted = await conf(['--tokens-file', reg, '--rotate', '--bind', `127.0.0.1:${port}`, '--json'], {json: (v: any) => !!v.bearer_token});
    await conf(['--tokens-file', b.path('r2.toml'), '--state-token-env', 'PEER_TOK'], {out: /minted/});
    await conf(['--tokens-file', b.path('r3.toml'), '--state-token-file', b.write('tok', 'map-peer-token-0123456789')], {out: /minted/});
    await conf(['--stdio', '--endpoint', `sqlite://${db}`, '--json'], {json: (v: any) => JSON.stringify(v).includes('--stdio')});

    const call = async (p: number, token: string): Promise<number> => {
      const r = await fetch(`http://127.0.0.1:${p}/mcp`, {
        method: 'POST',
        headers: {'content-type': 'application/json', accept: 'application/json, text/event-stream', authorization: `Bearer ${token}`},
        body: MCP_HELLO,
        signal: AbortSignal.timeout(10_000),
      });
      await r.body?.cancel();
      return r.status;
    };
    await b.start(['agent', 'mcp', '--bind', `127.0.0.1:${port}`, '--endpoint', db, '--tokens-file', reg, '--allow-origin', 'https://app.example.com', '--session-idle-ttl-secs', '60'], {
      url: `http://127.0.0.1:${port}/mcp`,
    });
    b.check('a minted token is accepted', (await call(port, String(minted.json?.bearer_token))) === 200);
    b.check('a wrong token is refused', (await call(port, 'imp_mcp_wrong')) === 401);

    const srv = await stateServer(b);
    const p2 = await freePort();
    const tok = `imp_mcp_${'c'.repeat(64)}`;
    await b.start(
      ['agent', 'mcp', '--bind', `127.0.0.1:${p2}`, '--endpoint', srv.url, '--state-token-env', 'PEER_TOK', '--name', 'map', '--display-name', 'Map', '--token-env', 'MCP_TOK', '--static-agent', '--allow-insecure-http', '--allow-insecure-tls'],
      {url: `http://127.0.0.1:${p2}/mcp`},
      {env: {...srv.env, MCP_TOK: tok}},
    );
    b.check('--token-env is accepted', (await call(p2, tok)) === 200);
    const remote = ['state', 'scope', '--url', srv.url, '--auth-token-env', 'OWNER_TOK'];
    await b.run([...remote, 'create', 'proj'], {env: srv.env, out: /proj/});
    const scoped = await b.run([...remote, 'mint', '--actor', 'agent:map', '--read', 'proj', '--write', 'proj', '--json'], {env: srv.env, out: /st1\./});
    // agent:map already runs unscoped on this server, so a scoped token must not take it over.
    const scopedMcp = (url: string, env: Record<string, string>, e = {}): Promise<RunResult> =>
      b.run(['mcp', '--stdio', '--name', 'map', '--endpoint', url, '--state-token-env', 'PEER_TOK', '--static-agent', '--scope-id', 'proj', '--scope-token-env', 'ST'], {env, stdin: MCP_HELLO, out: /"id":1/, ...e});
    const mint = (out: string): string => /st1\.[\w.-]+/.exec(out)?.[0] ?? '';
    await scopedMcp(srv.url, {...srv.env, ST: mint(scoped.out)}, {code: 1, out: undefined, err: /must not already be registered outside it/});
    const srv2 = await stateServer(b, [], 'srv2.db');
    const remote2 = ['state', 'scope', '--url', srv2.url, '--auth-token-env', 'OWNER_TOK'];
    await b.run([...remote2, 'create', 'proj'], {env: srv2.env, out: /proj/});
    const scoped2 = await b.run([...remote2, 'mint', '--actor', 'agent:map', '--read', 'proj', '--write', 'proj', '--json'], {env: srv2.env, out: /st1\./});
    await scopedMcp(srv2.url, {...srv2.env, ST: mint(scoped2.out)});

    const stdio = (args: string[], e = {}): Promise<RunResult> => b.run(['agent', 'mcp', '--stdio', '--name', 'map', ...args], {stdin: MCP_HELLO, out: /"id":1/, ...e});
    await stdio(['--endpoint', db]);
    await stdio(['--state', db]);
    await b.run(['mcp', '--stdio', '--name', 'map', '--state', db, '--principal', 'agent:map'], {stdin: MCP_HELLO, out: /"id":1/});
    await stdio(['--state-url-file', b.write('s.url', `sqlite://${db}`)]);
    const wrong = await stdio(['--endpoint', db, '--state-uid', 'f'.repeat(32)], {code: 1, out: undefined, err: /uid/i});
    await stdio(['--endpoint', db, '--state-uid', wrong.err.match(/[0-9a-f]{32}/g)?.find((u) => u !== 'f'.repeat(32)) ?? 'not printed']);
  },
};

const ui: Scenario = {
  name: 'ui',
  run: async (b) => {
    const db = b.path('s.db');
    const serve = async (args: readonly string[], env: Record<string, string> = {}): Promise<string> => {
      const port = await freePort();
      const url = `http://127.0.0.1:${port}`;
      await b.start(['ui', '--port', String(port), ...args], {url: `${url}/readyz`}, {env});
      return url;
    };
    const open = await serve(['--state', db, '--bind', '127.0.0.1', '--no-auth', '--no-hot-reload', '--stale-secs', '60', '--principal', 'human:map', '--states', `extra=${b.path('x.db')}`, '--state-listen']);
    b.check('the page loads', /Impromptu/.test(await (await fetch(open)).text()));
    const locked = await serve(['--state', b.path('l.db'), '--auth-token-env', 'UI_TOK', '--hot-reload', '--allow-remote', '--bind', '0.0.0.0'], {UI_TOK: 'map-ui-token-0123456789'});
    b.check('an auth token is required', (await fetch(`${locked}/stores/default/api/v1/commit`, {method: 'POST', headers: {'content-type': 'application/json', origin: locked}, body: '{"ops":[]}'})).status === 401);

    const srv = await stateServer(b);
    const port = await freePort();
    const site = `http://127.0.0.1:${port}`;
    await b.start(
      ['ui', '--listen', `127.0.0.1:${port}`, '--endpoint', `main=${srv.url}`, '--default-state', 'main', '--same-origin-proxy', '--cors-origin', 'https://app.example.com', '--trusted-proxy', '10.0.0.0/8'],
      {url: site},
    );
    b.check('the proxy reaches the State server', (await fetch(`${site}/stores/main/readyz`)).status === 200);
    b.write('site/index.html', '<!doctype html><title>Mine</title>', 0o644);
    const p2 = await freePort();
    const conf = b.write('ui.toml', `listen = "127.0.0.1:${p2}"\ndefault_store = "main"\n\n[[stores]]\nid = "main"\nurl = "${srv.url}"\n`);
    await b.start(['ui', '--ui-config', conf, '--ui-dir', b.path('site')], {url: `http://127.0.0.1:${p2}`});
    b.check('--ui-dir is served', /Mine/.test(await (await fetch(`http://127.0.0.1:${p2}`)).text()));

    await b.run(['ui', '--service', '--dry-run', '--state', db, '--json'], {json: (v: any) => v.dry_run && v.unit_content.includes(' ui ')});

    await b.run(['ui', 'schema', '--section', 'layout'], {json: (v: any) => v.schema_version === 1});
    await b.run(['ui', 'init-widget', 'clock', '--mode', 'frame', '--table', 'clock_rows'], {out: /clock/});
    await b.run(['ui', 'init-widget', 'clock', '--force'], {out: /clock/});
    await b.run(['ui', 'init-widget', 'plain', '--mode', 'spec', '--dir', b.path('plain')], {out: /plain/});
    await b.run(['ui', 'check', b.path('plain'), '--strict'], {out: /OK/});
    await b.run(['ui', 'check'], {out: /OK/});
    b.write('bad/widget.json', '{"nope":1}');
    await b.run(['ui', 'check', b.path('bad')], {code: 1});
  },
};

const uiDrive: Scenario = {
  name: 'ui-drive',
  run: async (b) => {
    const seen: Array<{path: string; body: any}> = [];
    const url = await serveHttp(b, (req, raw, res) => {
      const body = JSON.parse(raw || '{}');
      seen.push({path: req.url ?? '', body});
      if (req.headers['x-imp-turn-token'] !== 'map-turn') return reply(res, 401, {ok: false, code: 'E_UNAUTHORIZED'});
      if (req.url === '/api/ui/tools') return reply(res, 200, {ok: true, tab_id: 't1', surface_tainted: false, tools: [{name: 'ui__inspect', description: 'Inspect', inputSchema: {type: 'object'}, annotations: {door: 'read'}}]});
      if (req.url === '/api/ui/call') return reply(res, 200, {ok: true, tab_id: 't1', outcome: 'applied', result: {echo: body}});
      return reply(res, 200, {ok: true, tab_id: 't1', surface_tainted: false, state: {tab: 't1', epoch: 42}});
    });
    const env = {IMP_TURN_TOKEN: 'map-turn'};
    const sent = (k: string): string => JSON.stringify(seen.at(-1)?.body ?? {}).includes(k) ? '' : `the request lacks ${k}`;
    const has = (...ks: string[]) => (): unknown => ks.map(sent).find(Boolean) ?? true;
    const at = ['--url', url, '--json'];
    await b.run(['ui', 'state', ...at, '--tab', 't1', '--pane', 'p1', '--key', 'k1', '--depth', '3', '--max-bytes', '4096', '--cursor', 'c1', '--timeout-ms', '5000'], {
      env, json: (v: any) => v.state.epoch === 42, check: has('t1', 'p1', 'k1', '4096', 'c1'),
    });
    await b.run(['ui', 'state', ...at, '--ref', 'r1', '--state', b.path('s.db')], {env, check: has('r1')});
    await b.run(['ui', 'tools', ...at, '--tab', 't1', '--pane', 'p1', '--timeout-ms', '5000', '--state', b.path('s.db')], {env, json: (v: any) => v.tools.length === 1, check: has('t1', 'p1')});
    await b.run(
      ['ui', 'call', 'ui__act', '{"n":1}', ...at, '--tab', 't1', '--pane', 'p1', '--key', 'k1', '--item-key', 'i1', '--expect-epoch', '42', '--batch', 'b1', '--timeout-ms', '5000'],
      {env, json: (v: any) => v.outcome === 'applied', check: has('ui__act', 'p1', 'k1', 'i1', '42', 'b1')},
    );
    await b.run(['ui', 'call', 'ui__act', '--args', '{"n":2}', '--ref', 'r1', '--state', b.path('s.db'), ...at], {env, check: has('"n":2', 'r1')});
    await b.run(['ui', 'state', ...at], {code: 6, out: /E_UNAUTHORIZED/});
  },
};

const run: Scenario = {
  name: 'run',
  run: async (b) => {
    const db = b.path('s.db');
    const r = (args: string[], e = {}): Promise<RunResult> => b.run(['run', ...args], e);
    await r(['--prompt', 'hello'], {out: /echo: hello/});
    const first = await r(['-p', 'one', '--json'], {json: (v: any) => existsSync(v.tape_path)});
    const tape = String(first.json?.tape_path);
    const session = /"session_id":\s*"([^"]+)"/.exec(existsSync(tape) ? readFileSync(tape, 'utf8') : '')?.[1] ?? 'missing';
    await r(['-p', 'two', '--resume', session, '--json'], {json: (v: any) => v.tape_path === tape && readFileSync(tape, 'utf8').includes('two')});
    await r(['-p', 'three', '--fork', `${session}:turn-1`, '--json'], {json: (v: any) => v.tape_path !== tape && existsSync(v.tape_path)});
    await r(['-p', 'four', '--resume', 'no-such-session'], {code: 1});
    await r(['-p', 'hi', '--keep-alive', '--idle-timeout-ms', '300'], {out: /echo: hi/});
    b.write('skills/one/SKILL.md', '---\nname: one\ndescription: A skill.\n---\nHello.\n', 0o644);
    await r(
      ['-p', 'hi', '--state', db, '--role', 'reviewer', '--context-tokens', '20000', '--timeout', '30', '--skills', b.path('skills'), '--bashrc', b.write('rc.sh', 'export A=1\n'), '--states', `extra=${b.path('x.db')}`, '--state-listen'],
      {out: /echo: hi/},
    );
    await r(['-p', 'hi', '--principal', 'lead'], {out: /echo: hi/});
    b.write('model.sh', `#!/bin/sh\ncat >/dev/null\nprintf '{"calls":[{"id":"r1","name":"return_output","args":{"answer":42}}],"tokens_in":1,"tokens_out":1}\\n'\n`, 0o755);
    const scripted = b.write('model.toml', `[models]\ncmd = "/bin/sh ${b.path('model.sh')}"\ntimeout_secs = 15\n`);
    await b.run(['--config', scripted, 'run', '-p', 'give', '--output-schema', '{"type":"OBJECT","properties":{"answer":{"type":"INTEGER"}},"required":["answer"]}', '--json'], {json: (v: any) => v.output.answer === 42});
    await r(['-p', 'hi', '--model', 'echo'], {out: /echo: hi/});
    await r(['-p', 'hi', '--output-schema', '{"type":"object"}'], {code: 1});
    b.write('layer/plugins/extra/plugin.toml', 'name = "extra"\nversion = "0.1.0"\n', 0o644);
    const cfg = b.write('stack.toml', `[[stack]]\nlabel = "mine"\npath = "${b.path('layer')}"\n`);
    await b.run(['--config', cfg, 'run', '-p', 'hi', '--stack', 'mine'], {out: /echo: hi/});
    const port = await freePort();
    await b.start(['run', '--ui', '--ui-port', String(port), '--keep-alive', '--state', db], {url: `http://127.0.0.1:${port}/readyz`});

    const key = 'ab'.repeat(32);
    const sdb = b.path('scoped.db');
    await b.run(['state', 'seed', '--state', sdb, '--owner', 'human:owner']);
    await b.run(['state', 'scope', 'create', 'proj', '--state', sdb]);
    const tok = await b.run(['state', 'scope', 'mint', '--actor', 'agent:agent', '--read', 'proj', '--write', 'proj', '--state', sdb, '--secret-env', 'SIGN'], {env: {SIGN: key}});
    const st = /st1\.[\w.-]+/.exec(tok.out)?.[0] ?? '';
    await r(['-p', 'hi', '--state', sdb, '--scope-id', 'proj', '--scope-token-env', 'ST'], {env: {ST: st, IMP_STORE_ADMIN_TOKEN: key}, out: /echo: hi/});
    const env = {ST: st, IMP_STORE_ADMIN_TOKEN: key};
    const bound = ['--state', sdb, '--scope-id', 'proj', '--scope-token-env', 'ST'];
    await b.run(['state', ...bound], {env, stdin: '{"jsonrpc":"2.0","id":1,"method":"store/head","params":{}}\n', out: /"id":1/});
    const sock = b.path('scoped.sock');
    await b.start(['serve', '--unix', sock, ...bound, '--resume', session, '--output-schema', '{"type":"object"}'], {file: sock}, {env});
    const sock2 = b.path('fork.sock');
    const uiPort = await freePort();
    await b.start(['serve', '--unix', sock2, '--fork', `${session}:turn-1`, '--ui', '--ui-port', String(uiPort)], {url: `http://127.0.0.1:${uiPort}/readyz`});
  },
};

const serveNet: Scenario = {
  name: 'serve-net',
  run: async (b) => {
    const port = await freePort();
    await b.start(['serve', '--http', `127.0.0.1:${port}`, '--bearer-token-env', 'NET_TOK'], {url: `http://127.0.0.1:${port}/`}, {env: {NET_TOK: 'map-net-token-0123456789'}});
    const db = b.path('s.db');
    b.write('skills/one/SKILL.md', '---\nname: one\ndescription: A skill.\n---\nHello.\n', 0o644);
    b.write('layer/plugins/extra/plugin.toml', 'name = "extra"\nversion = "0.1.0"\n', 0o644);
    const cfg = b.write('stack.toml', `[[stack]]\nlabel = "mine"\npath = "${b.path('layer')}"\n`);
    const options = [
      '--state', db, '--model', 'echo', '--context-tokens', '20000', '--role', 'reviewer', '--timeout', '30', '--skills', b.path('skills'), '--bashrc', b.write('rc.sh', 'export A=1\n'),
      '--stack', 'mine', '--states', `extra=${b.path('x.db')}`, '--principal', 'lead', '--state-listen',
    ];
    const sock = b.path('net.sock');
    await b.start(['--config', cfg, 'serve', '--unix', sock, ...options], {file: sock});
    await b.run(['serve'], {code: 1, err: /--http/});
  },
};

/** Tailscale stand-in that keeps its Serve mapping in a file. */
function fakeTailscale(b: Box): void {
  const on = b.path('ts-on');
  b.stub(
    'tailscale',
    `case "$1" in
  version) echo 1.90.0 ;;
  status) printf '%s\\n' '{"BackendState":"Running","Self":{"DNSName":"map.tail1234.ts.net."},"CurrentTailnet":{"Name":"tail1234.ts.net","MagicDNSEnabled":true},"CertDomains":["map.tail1234.ts.net"]}' ;;
  lock) printf '%s\\n' '{"Enabled":false}' ;;
  cert) exit 0 ;;
  serve)
    case "$*" in
      *status*) if [ -s '${on}' ]; then cat '${on}'; else echo '{}'; fi ;;
      *off*|*reset*) : > '${on}' ;;
      *) target=""; port=443
         for a in "$@"; do case "$a" in --https=*) port=\${a#--https=} ;; http://*) target=$a ;; esac; done
         printf '{"TCP":{"%s":{"HTTPS":true}},"Web":{"map.tail1234.ts.net:%s":{"Handlers":{"/":{"Proxy":"%s"}}}}}\\n' "$port" "$port" "$target" > '${on}' ;;
    esac ;;
esac`,
  );
}

const lifecycle: Scenario = {
  name: 'up',
  run: async (b) => {
    const port = await freePort();
    const up = ['up', '--port', String(port), '--no-tailscale', '--no-setup', '--localhost-only', '--non-interactive'];
    b.defer(async () => {
      await b.run(['down']);
    });
    await b.run([...up, '--dry-run'], {out: new RegExp(`127\\.0\\.0\\.1:${port}`)});
    await b.run([...up, '--detach'], {out: new RegExp(String(port)), timeoutMs: 120_000});
    const url = `http://127.0.0.1:${port}`;
    b.check('the app answers after `up --detach`', (await fetch(`${url}/readyz`).catch(() => undefined))?.ok);
    await b.run(['status', '--json'], {json: (v: any) => v.triad.running === true});
    await b.run(['doctor', '--json'], {json: (v: any) => v.summary.fail === 0});

    // Pair a device with the live server, then revoke it.
    const offer = await b.run(['pair', '--no-wait', '--label', 'Map phone', '--ttl', '60', '--json'], {json: (v) => !!v});
    b.check('pairing prints a code', /[A-Z0-9]{4}-[A-Z0-9]{4}/.test(offer.out));
    const code = /[A-Z0-9]{4}-[A-Z0-9]{4}/.exec(offer.out)?.[0];
    const redeem = await fetch(`${url}/api/auth/pair/web`, {
      method: 'POST',
      headers: {'content-type': 'application/json', origin: url},
      body: JSON.stringify({code, device_label: 'Map phone', platform: 'web'}),
    }).catch(() => undefined);
    b.check('the code can be redeemed', redeem?.ok, `HTTP ${redeem?.status}`);
    const list = await b.run(['pair', '--list', '--json'], {json: (v) => JSON.stringify(v).includes('dev_')});
    const dev = /dev_[\w-]+/.exec(list.out)?.[0] ?? 'dev_missing';
    await b.run(['pair', '--revoke', dev], {out: new RegExp(dev)});
    await b.run(['pair', '--revoke-all'], {out: /revoke/i});
    await b.run(['pair', '--list', '--json'], {json: (v: any) => v.devices.every((d: any) => d.revoked_at_ms > 0) });

    await b.run(['down', '--dry-run'], {out: /dry.run/i});
    await b.run(['status', '--json'], {json: (v: any) => v.triad.running === true || '`down --dry-run` stopped it'});
    await b.run(['down'], {out: /stopped/i});
    b.check('the app is gone after `down`', !(await fetch(`${url}/readyz`).catch(() => undefined)));

    await b.run([...up, '--detach', '--pair'], {out: /[A-Z0-9]{4}-[A-Z0-9]{4}/, timeoutMs: 120_000});
    await b.run(['down'], {out: /stopped/i});

    const p2 = await freePort();
    const dd = b.path('dd');
    await b.start(['up', '--supervised', '--port', String(p2), '--no-tailscale', '--data-dir', dd, '--state', b.path('own.db')], {url: `http://127.0.0.1:${p2}/readyz`}, {timeoutMs: 120_000});
    await b.run(['down', '--data-dir', dd], {out: /stopped/i});
  },
};

const service: Scenario = {
  name: 'up-service',
  run: async (b) => {
    const port = String(await freePort());
    await b.run(['up', '--init-only', '--port', port], {check: () => existsSync(join(b.cfg, 'impromptu/config.toml'))});
    await b.run(['up', '--setup', '--non-interactive', '--dry-run', '--port', port, '--url', `http://10.0.0.1:${port}`], {out: /dry-run/});
    await b.run(['up', '--service', '--no-tailscale', '--port', port, '--json'], {json: (v) => existsSync(v.unit_path), check: () => /systemctl|launchctl/.test(b.calls())});
    await b.run(['status'], {out: /Service:\s+(?!not_installed)/});
    await b.run(['down', '--uninstall-service'], {out: /service|unit|stopped/i});
    await b.run(['status'], {out: /Service:\s+not_installed/});
    await b.run(['state', '--http', `127.0.0.1:${port}`, '--service', '--dry-run', '--json'], {json: (v: any) => v.dry_run && v.unit_content.includes(' state ')});
  },
};

const tailscale: Scenario = {
  name: 'up-tailscale',
  run: async (b) => {
    fakeTailscale(b);
    const port = String(await freePort());
    await b.run(['up', '--init-only', '--port', port]);
    await b.run(['up', '--tailscale', '--dry-run', '--https-port', '8443'], {out: /--https=8443/, check: () => !/serve --bg/.test(b.calls())});
    await b.run(['up', 'tailscale', '--init-only', '--force', '--https-port', '8443', '--port', port], {check: () => /serve --bg --https=8443/.test(b.calls())});
    await b.run(['down', '--tailscale-off', '--https-port', '8443'], {check: () => /8443.*off|off.*8443/.test(b.calls())});
  },
};

const pair: Scenario = {
  name: 'pair',
  run: async (b) => {
    const p = (args: string[], e = {}): Promise<RunResult> => b.run(['pair', '--no-wait', ...args], e);
    const url = 'http://192.168.1.20:7700';
    await p(['--url', url, '--qr'], {out: /192\.168\.1\.20/});
    await p(['--url', url, '--no-qr', '--read-only'], {out: /read/i});
    await p(['--url', url, '--native-qr', '--json'], {json: (v: any) => JSON.stringify(v).includes('impromptu://pair')});
    await p(['--open', '--no-qr'], {env: {DISPLAY: ':0'}, check: () => /open/.test(b.calls()) || 'no browser was opened'});
    const boot = ['--cloud-bootstrap', '--url', 'https://map.example.com'];
    const one = await p(boot, {out: /map\.example\.com\/\?pair=/});
    await p([...boot, '--regenerate'], {check: (r: RunResult) => r.out !== one.out || 'the old link was reused'});
    await p([...boot, '--regenerate', '--add-device'], {out: /pair=/});
    await p(['--ttl', '0'], {code: 2, err: /1\.\.=3600/});
  },
};

/** `[upgrade]` config whose detector and updater are local scripts. */
function upgradeConfig(b: Box): string {
  b.write('check.sh', `#!/bin/sh\necho '{"available":true,"current":"v1","latest":"v2"}'\n`, 0o755);
  b.write('update.sh', `#!/bin/sh\necho updated >> '${b.path('updated')}'\n`, 0o755);
  mkdirSync(b.path('stage'), {recursive: true});
  mkdirSync(b.path('bins'), {recursive: true});
  b.write('stage/imp', '#!/bin/sh\necho new\n', 0o755);
  b.write('bins/imp', '#!/bin/sh\necho old\n', 0o755);
  return b.write(
    'up.toml',
    `[upgrade]\nenabled = true\nallow_source_build = true\n\n[upgrade.detector]\nkind = "command"\nargv = ["/bin/sh", "${b.path('check.sh')}"]\npoll_secs = 60\n\n` +
      `[upgrade.updater]\nkind = "precompiled_binary"\nsource_dir = "${b.path('stage')}"\nbin_dir = "${b.path('bins')}"\n\n[upgrade.autoreload]\nkind = "noop"\n`,
  );
}

const upgrade: Scenario = {
  name: 'upgrade',
  run: async (b) => {
    const cfg = upgradeConfig(b);
    const u = (args: string[], e = {}): Promise<RunResult> => b.run(['--config', cfg, 'upgrade', ...args], e);
    await u(['--check'], {out: /v2/});
    await u(['check'], {out: /v2/});
    await u(['--dry-run'], {check: () => readFileSync(b.path('bins/imp'), 'utf8').includes('old') || '--dry-run replaced the binary'});
    await u(['sync', '--dry-run'], {out: /available=true/});
    await u(['sync', '--force'], {check: () => readFileSync(b.path('bins/imp'), 'utf8').includes('new') || 'the binary was not replaced'});
    await u(['rollback', '--bin-dir', b.path('bins'), '--binary', 'imp', '--dry-run'], {check: () => readFileSync(b.path('bins/imp'), 'utf8').includes('new')});
    await u(['rollback', '--bin-dir', b.path('bins'), '--binary', 'imp'], {check: () => readFileSync(b.path('bins/imp'), 'utf8').includes('old')});

    // Slots: stage and apply the binary under test, twice, then roll back.
    const dd = b.path('dd');
    const version = ((await b.run(['version', '--json'])).json?.version ?? '') as string;
    b.write('uidir/index.html', '<title>x</title>', 0o644);
    const bin = ['--bin', b.impBin, '--expected-version', version];
    const slow = {timeoutMs: 120_000};
    const staged = await u(['stage', '--data-dir', dd, '--slot', 's1', ...bin, '--ui-dir', b.path('uidir'), '--target-rev', 'r1', '--skip-canary-http', '--json'], {...slow, json: (v: any) => !!v});
    const dir = /[^"]*slots\/staging-[^"/]+/.exec(staged.out)?.[0] ?? b.path('missing');
    await u(['apply', '--data-dir', dd, '--slot', 's1', '--staging-dir', dir, '--target-rev', 'r1', '--soak-secs', '0'], slow);
    await u(['apply', '--data-dir', dd, '--slot', 's2', ...bin, '--ui-dir', b.path('uidir'), '--soak-secs', '0', '--force'], slow);
    await u(['status', '--data-dir', dd, '--json'], {json: (v: any) => JSON.stringify(v).includes('s2')});
    await u(['--status', '--data-dir', dd], {out: /current=s2/});
    await u(['rollback', '--data-dir', dd, '--slot', 's2', '--reason', 'map test'], slow);
    await u(['--status', '--data-dir', dd], {out: /current=s1/});
    await u([...bin, '--data-dir', dd, '--slot', 's3', '--ui-dir', b.path('uidir'), '--soak-secs', '0', '--force'], slow);
    await u(['--rollback', '--data-dir', dd, '--slot', 's3', '--reason', 'map test'], slow);

    // Source builds call a stand-in `cargo`, so only the plumbing is tested.
    b.write('src/Cargo.toml', '[workspace]\n');
    b.stub('cargo', `mkdir -p "\${CARGO_TARGET_DIR:-target}/release"\ncp '${b.impBin}' "\${CARGO_TARGET_DIR:-target}/release/imp"`);
    await u(['stage', '--data-dir', dd, '--slot', 's4', '--repo', b.path('src'), '--skip-frontend', '--skip-canary-http'], {...slow, check: () => /cargo .*build/.test(b.calls())});
    await u(['apply', '--data-dir', dd, '--slot', 's5', '--repo', b.path('src'), '--soak-secs', '0'], slow);
    await u(['--repo', b.path('src'), '--data-dir', dd, '--slot', 's6', '--soak-secs', '0'], slow);
    // A release download, from a local server instead of GitHub.
    const asked: string[] = [];
    const rel = await serveHttp(b, (q, _b, res) => {
      asked.push(q.url ?? '');
      reply(res, 404, {});
    });
    await b.run(['upgrade', '--version', 'v9.9.9', '--dry-run'], {env: {IMP_RELEASE_BASE_URL: rel}, out: /v9\.9\.9/});
  },
};

/** Checkout whose verify scripts print their arguments. */
function stubRepo(b: Box): string {
  b.write('repo/Cargo.toml', '[workspace]\nmembers = []\n');
  b.write('repo/tools/verify/map.ts', '// stand-in\n');
  b.write('repo/skills/review/references/ui-rubric.md', '# Rubric\n');
  const out = `o=""; p=""; for a in "$@"; do [ "$p" = "--out" ] && o="$a"; p="$a"; done
if [ -n "$o" ]; then mkdir -p "$o"; echo '{"affected_files":[]}' > "$o/coverage.json"; echo '{}' > "$o/map.json"; echo '{}' > "$o/checklist.json"; echo '# c' > "$o/checklist.md"; echo '# h' > "$o/coverage_holes.md"; fi`;
  for (const s of ['map', 'doctor', 'compile', 'test', 'mutants', 'visual_checks']) {
    b.write(`repo/tools/verify/${s}.sh`, `#!/bin/sh\necho "${s}: $*"\n${s === 'map' ? out : ''}\n`, 0o755);
  }
  return b.path('repo');
}

const projectTools: Scenario = {
  name: 'map-and-test',
  run: async (b) => {
    const repo = stubRepo(b);
    const m = (args: string[], want: RegExp): Promise<RunResult> => b.run(['map', ...args, '--repo', repo], {out: want});
    const o = b.path('out');
    await m(['--scope', 'packages/x', '--holes', '--max-holes', '3', '--fail-on-holes', '--tsc', '/x/tsc'], /--scope packages\/x .*--tsc \/x\/tsc --holes --max-holes 3 --fail-on-holes/);
    await m(['--root', b.dir, '--coverage', '--affected', 'main', '--files', 'a.ts', '--checklist'], /coverage --root .*--affected main --files a\.ts --checklist/);
    for (const f of ['json', 'md', 'both']) await m(['--format', f], new RegExp(`--format ${f}`));
    for (const s of ['dark', 'light']) await m(['--live', '--scheme', s], new RegExp(`--live.*--scheme ${s}`));
    for (const l of ['seeded', 'imp']) await m(['--live-mode', l, '--imp-bin', b.impBin], new RegExp(`--live-mode ${l} --imp-bin /`));
    await m(['--live-mode', 'url', '--url', 'http://127.0.0.1:1', '--timeout-ms', '9'], /--live-mode url .*--timeout-ms 9/);
    await m(['--screenshots', '--out', o, '--filter', 'tasks', '--viewports', '800x600'], /--screenshots.*--filter tasks --viewports 800x600/);
    await m(['--explore', '--out', o], /--imp-bin \/.* --explore/);
    await m(['--check', '--out', o], /--check/);
    await m(['--cli'], /--imp-bin \/.* --cli/);
    await b.run(['map', '--repo', repo, '--', '--jobs', '2'], {out: /--jobs 2/});
    await b.run(['map', 'extract', '--repo', repo, '--', '--jobs', '2'], {out: /map: extract .*--jobs 2/});
    await b.run(['map', 'coverage', '--repo', repo, '--', '--jobs', '2'], {out: /map: coverage .*--jobs 2/});

    const t = (args: string[], want: RegExp): Promise<RunResult> => b.run(['test', ...args, '--repo', repo], {out: want});
    await t(['impromptu', '--fast'], /test: .*--fast/);
    await t(['--all', '--skip-build-fe', '--dry-run'], /doctor\.sh[\s\S]*compile\.sh[\s\S]*test\.sh/);
    await t(['--checks'], /doctor: --strict/);
    await t(['--compile'], /compile:/);
    await t(['--ui', '--require-cdp', '--include-quarantined'], /test: .*--ui/);
    await t(['--full-ui'], /test: .*--full-ui/);
    await t(['--mutants'], /mutants:/);
    await t(['--affected', 'main', '--files', 'a.rs', '--scope', 'packages/x', '--fail-on-holes'], /map: coverage .*--affected main/);
    await t(['--visual'], /visual_checks: .*frontend/);
    for (const v of ['frontend', 'server', 'all']) await t(['--visual-tier', v], new RegExp(`--tier ${v}`));
    await b.run(['test', '--repo', repo, '--', '--nocapture'], {out: /--nocapture/});
    const agentic = ['--agentic', '--out', o, '--rubric', join(repo, 'skills/review/references/ui-rubric.md'), '--filter', 'tasks', '--url', 'http://127.0.0.1:1', '--viewports', '800x600'];
    await t([...agentic, '--scheme', 'dark', '--prepare-only'], /map: .*--scheme dark/);
    b.write('judge.sh', `#!/bin/sh\necho '{"verdict":"pass","summary":"fine","findings":[]}'\n`, 0o755);
    await t(['--agentic', '--out', o, '--no-screenshots', '--judge-cmd', b.path('judge.sh')], /pass/);
    await t(['--agentic', '--out', o, '--scheme', 'light', '--prepare-only'], /--scheme light/);
  },
};

const pipes: Scenario = {
  name: 'pipes',
  run: async (b) => {
    // `imp ... | head` must end quietly when the reader goes away.
    const r = spawnSync('bash', ['-c', `'${b.impBin}' inspect cli --json | head -n 1; echo "exit \${PIPESTATUS[0]}"`], {env: b.env(), encoding: 'utf8'});
    b.check('closing the pipe early does not crash', !/panicked/.test(r.stderr) && !/exit 101/.test(r.stdout), `${r.stdout}${r.stderr}`);
  },
};

const everywhere: Scenario = {
  name: 'state-option',
  run: async (b) => {
    // `--state` is accepted by every command, so scripts can always pass it.
    const db = b.path('s.db');
    const repo = stubRepo(b);
    b.write('w/widget.json', '{}');
    for (const args of [
      ['version'], ['status'], ['secret', 'list'], ['pkg', 'list', '--slots'], ['upgrade', '--status'], ['pair', '--list'], ['down', '--dry-run'],
      ['up', '--dry-run', '--no-tailscale'], ['map', '--repo', repo], ['test', '--repo', repo, '--dry-run'], ['ui', 'schema'], ['ui', 'init-widget', 'one'], ['ui', 'check'],
    ]) {
      await b.run([...args, '--state', db], {out: /./});
    }
    await b.run(['--state', db, 'status']);
  },
};

export const SCENARIOS: readonly Scenario[] = [
  lifecycle, upgrade, mirror, postgres, mcp, agentLocal, ui, run, inspect, packages, packageDev, automations, stateHttp, scopes, backup, stateSocket,
  uiDrive, pair, service, tailscale, projectTools, general, doctor, secrets, serveNet, pipes, everywhere,
];
