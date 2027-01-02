// Command-line half of the app map (`map.ts --cli`).
//
// The list of commands, options, and accepted values comes from the built
// binary itself (`imp inspect cli --json`), so nothing has to be registered by
// hand. Each one is then run for real in a throwaway home by the scenarios in
// map_cli_scenarios.ts, and by generic probes for help text and bad input. An
// item counts as run only when a command that used it gave the expected result.
// Runtime: Node.js >= 22.18 (native erasable TypeScript).

import {type ChildProcess, spawn, spawnSync} from 'node:child_process';
import {
  accessSync,
  chmodSync,
  constants,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {delimiter, dirname, join} from 'node:path';

/** One argument of a command, as reported by `imp inspect cli`. */
export interface TreeArg {
  readonly id: string;
  readonly long: string | null;
  readonly short: string | null;
  readonly aliases: readonly string[];
  readonly positional: boolean;
  readonly required: boolean;
  readonly global: boolean;
  readonly hidden: boolean;
  readonly takes_value: boolean;
  readonly value_optional: boolean;
  readonly require_equals: boolean;
  readonly multiple: boolean;
  readonly last: boolean;
  readonly values: readonly string[];
  readonly help: string;
}

/** One command, addressed by its full path (`imp state seed`). */
export interface TreeCommand {
  readonly path: string;
  readonly about: string;
  readonly aliases: readonly string[];
  readonly hidden: boolean;
  readonly needs_subcommand: boolean;
  readonly args: readonly TreeArg[];
}

/** The whole `imp` command tree. */
export interface CliTree {
  readonly schema: string;
  readonly version: string;
  readonly commands: readonly TreeCommand[];
}

/** One thing a user can type: a command, option, positional, or listed value. */
export interface CliItem {
  readonly id: string;
  readonly kind: 'command' | 'option' | 'argument' | 'value';
  readonly command: string;
  readonly hidden: boolean;
  readonly help: string;
}

/** `cli` section of map.json. */
export interface CliMap {
  readonly version: string;
  readonly counts: {
    readonly commands: number;
    readonly options: number;
    readonly arguments: number;
    readonly values: number;
    readonly total: number;
  };
  readonly items: readonly CliItem[];
}

/** A wrong result, crash, or inconsistency seen while running commands. */
export interface CliFinding {
  readonly key: string;
  readonly kind: string;
  readonly where: string;
  readonly detail: string;
  readonly argv: readonly string[];
}

/** Item plus how it was reached. */
export interface CliItemResult extends CliItem {
  readonly status: 'run' | 'not_run';
  /** Scenarios that used the item and got the expected result. */
  readonly scenarios: readonly string[];
}

/** Result of one `--cli` run (cli.json). */
export interface CliReport {
  readonly schema_version: 1;
  readonly version: string;
  readonly items: readonly CliItemResult[];
  readonly findings: readonly CliFinding[];
  readonly scenarios: number;
  readonly commands_run: number;
  readonly probes: number;
}

/** `cli` key of map_baseline.json: every exception needs a reason. */
export interface CliBaseline {
  readonly not_run: Readonly<Record<string, string>>;
  readonly accepted: Readonly<Record<string, string>>;
}

const EMPTY_BASELINE: CliBaseline = {not_run: {}, accepted: {}};

/** Display name of an argument (`--json`, `<id>`). */
export function argName(a: TreeArg): string {
  if (a.long) return `--${a.long}`;
  if (a.short) return `-${a.short}`;
  return `<${a.id}>`;
}

/** Lists every command, option, positional, and accepted value in the tree. */
export function cliItems(tree: CliTree): CliItem[] {
  const out: CliItem[] = [];
  for (const c of tree.commands) {
    out.push({id: c.path, kind: 'command', command: c.path, hidden: c.hidden, help: c.about});
    for (const a of c.args) {
      const id = `${c.path} ${argName(a)}`;
      const hidden = c.hidden || a.hidden;
      out.push({id, kind: a.positional ? 'argument' : 'option', command: c.path, hidden, help: a.help});
      for (const v of a.values) {
        out.push({id: `${id}=${v}`, kind: 'value', command: c.path, hidden, help: a.help});
      }
    }
  }
  return out;
}

/** Builds the deterministic `cli` section of map.json. */
export function cliMap(tree: CliTree): CliMap {
  const items = cliItems(tree);
  const n = (k: CliItem['kind']): number => items.filter((i) => i.kind === k).length;
  return {
    version: tree.version,
    counts: {
      commands: n('command'),
      options: n('option'),
      arguments: n('argument'),
      values: n('value'),
      total: items.length,
    },
    items,
  };
}

/** What a command line uses, resolved against the tree the way clap reads it. */
export interface ResolvedArgv {
  readonly command: string;
  readonly items: readonly string[];
  /** Index in `argv` of the top-level command word, or -1. */
  readonly top: number;
  readonly error?: string;
}

/** Resolves `argv` (without the program name) to the map items it uses. */
export function resolveArgv(tree: CliTree, argv: readonly string[]): ResolvedArgv {
  const byPath = new Map(tree.commands.map((c) => [c.path, c]));
  const root = tree.commands[0]!;
  // `imp help <command>` prints the same text as `imp <command> --help`.
  if (argv[0] === 'help') return {command: root.path, items: [root.path], top: -1};
  const chain: TreeCommand[] = [root];
  const items = new Set<string>([root.path]);
  let top = -1;
  let error: string | undefined;
  let positionals = 0;
  let onlyPositional = false;
  const cur = (): TreeCommand => chain[chain.length - 1]!;

  const credit = (owner: TreeCommand, a: TreeArg, value?: string): void => {
    const id = `${owner.path} ${argName(a)}`;
    items.add(id);
    if (value !== undefined) {
      for (const v of value.split(',')) if (a.values.includes(v)) items.add(`${id}=${v}`);
    }
  };
  const find = (match: (a: TreeArg) => boolean): {owner: TreeCommand; arg: TreeArg} | undefined => {
    for (let i = chain.length - 1; i >= 0; i -= 1) {
      const owner = chain[i]!;
      const arg = owner.args.find((a) => !a.positional && (i === chain.length - 1 || a.global) && match(a));
      if (arg) return {owner, arg};
    }
    return undefined;
  };
  const positional = (value: string): void => {
    const slots = cur().args.filter((a) => a.positional && a.last === onlyPositional);
    const all = slots.length > 0 ? slots : cur().args.filter((a) => a.positional);
    const slot = all[Math.min(positionals, all.length - 1)];
    if (!slot || (positionals >= all.length && !slot.multiple)) {
      error ??= `unexpected argument '${value}' for '${cur().path}'`;
      return;
    }
    credit(cur(), slot, value);
    positionals += 1;
  };

  for (let i = 0; i < argv.length; i += 1) {
    const tok = argv[i]!;
    if (onlyPositional) {
      positional(tok);
      continue;
    }
    if (tok === '--') {
      onlyPositional = true;
      positionals = 0;
      continue;
    }
    if (tok.startsWith('-') && tok.length > 1) {
      const eq = tok.startsWith('--') ? tok.indexOf('=') : -1;
      const name = eq > 0 ? tok.slice(0, eq) : tok;
      if (['--help', '-h', '--version', '-V'].includes(name)) {
        // `--version` is also a real option of `imp upgrade`.
        const own = find((a) => `--${a.long}` === name);
        if (!own) continue;
      }
      const hit = find((a) => `--${a.long}` === name || `-${a.short}` === name || a.aliases.some((x) => `--${x}` === name));
      if (!hit) {
        error ??= `unknown option '${name}' for '${cur().path}'`;
        continue;
      }
      let value: string | undefined = eq > 0 ? tok.slice(eq + 1) : undefined;
      if (hit.arg.takes_value && value === undefined && !hit.arg.require_equals) {
        const next = argv[i + 1];
        if (next !== undefined && !(hit.arg.value_optional && next.startsWith('-'))) {
          value = next;
          i += 1;
        }
      }
      credit(hit.owner, hit.arg, value);
      continue;
    }
    const prefix = `${cur().path} `;
    const sub =
      positionals === 0
        ? (byPath.get(prefix + tok) ??
          tree.commands.find((c) => c.path.startsWith(prefix) && !c.path.slice(prefix.length).includes(' ') && c.aliases.includes(tok)))
        : undefined;
    if (sub) {
      if (top < 0) top = i;
      chain.push(sub);
      items.add(sub.path);
      positionals = 0;
    } else {
      positional(tok);
    }
  }
  return {command: cur().path, items: [...items], top, ...(error !== undefined ? {error} : {})};
}

/** Reads the command tree from a built binary. */
export function readCliTree(impBin: string): CliTree {
  const dir = mkdtempSync(join(tmpdir(), 'imp-map-tree-'));
  try {
    const res = spawnSync(impBin, ['inspect', 'cli', '--json'], {
      encoding: 'utf8',
      env: {HOME: dir, PATH: process.env['PATH'] ?? '', NO_COLOR: '1'},
      maxBuffer: 64 << 20,
    });
    if (res.status !== 0) {
      throw new Error(`'${impBin} inspect cli --json' failed (rebuild imp from this checkout): ${(res.stderr || res.error?.message || '').trim()}`);
    }
    const tree = JSON.parse(res.stdout) as CliTree;
    if (tree.schema !== 'imp.inspect.cli@v1') throw new Error(`unexpected command tree schema '${tree.schema}'`);
    return tree;
  } finally {
    rmSync(dir, {recursive: true, force: true});
  }
}

/** Finished command. */
export interface RunResult {
  readonly argv: readonly string[];
  readonly code: number | null;
  readonly out: string;
  readonly err: string;
  /** Parsed stdout when it is one JSON value. */
  readonly json: any; // eslint-disable-line @typescript-eslint/no-explicit-any
}

/** What a scenario step must see for its command to count as run. */
export interface Expect {
  /** Expected exit code (default 0). */
  readonly code?: number;
  /** Text stdout must match. */
  readonly out?: RegExp;
  /** Text stderr must match. */
  readonly err?: RegExp;
  /** Check on parsed stdout, which must be JSON: a falsy value fails, a string is the reason it failed. */
  readonly json?: (v: any) => unknown; // eslint-disable-line @typescript-eslint/no-explicit-any
  /** Any further check, with the same convention as `json`. */
  readonly check?: (r: RunResult) => unknown;
  /**
   * Count the options as run although the command exits non-zero. Only for
   * options whose purpose is that exit code, such as `--check`.
   */
  readonly counts?: boolean;
  readonly env?: Readonly<Record<string, string>>;
  readonly stdin?: string;
  readonly cwd?: string;
  readonly timeoutMs?: number;
}

/** Long-running command started by a scenario. */
export interface Running {
  readonly proc: ChildProcess;
  readonly out: () => string;
  readonly err: () => string;
  /** Stops it with SIGTERM and returns its exit code. */
  readonly stop: () => Promise<number | null>;
}

/** A named sequence of commands sharing one throwaway home. */
export interface Scenario {
  readonly name: string;
  readonly run: (box: Box) => Promise<void>;
  /** Returns a reason when the host cannot run it (for example, no PostgreSQL). */
  readonly skip?: () => string | undefined;
}

/** Tools a scenario may use; everything else on PATH is hidden from `imp`. */
const REAL_TOOLS = [
  'sh', 'bash', 'env', 'printf', 'cat', 'ls', 'mkdir', 'cp', 'mv', 'ln', 'chmod', 'sleep', 'date', 'uname', 'id',
  'true', 'false', 'head', 'tail', 'sed', 'grep', 'awk', 'tr', 'cut', 'sort', 'wc', 'dirname', 'basename', 'readlink',
  'tar', 'gzip', 'git', 'node', 'python3', 'ps', 'touch', 'test', 'tee', 'xargs', 'find', 'mktemp',
];

/** Host tools `imp` can call that would change the real machine. */
const STUBBED_TOOLS = ['tailscale', 'systemctl', 'launchctl', 'loginctl', 'brew', 'curl', 'open', 'xdg-open', 'sudo', 'security', 'secret-tool', 'cargo'];

/** Values that must never appear in any output. */
const CANARY = 'imp-map-canary-7f3a91';

const ANSI = /\x1b\[/;

/** Returns a loopback port that was free a moment ago. */
export function freePort(): Promise<number> {
  return new Promise((ok, no) => {
    const s = createServer();
    s.once('error', no);
    s.listen(0, '127.0.0.1', () => {
      const a = s.address();
      const port = typeof a === 'object' && a ? a.port : 0;
      s.close(() => ok(port));
    });
  });
}

function which(name: string): string | undefined {
  for (const d of (process.env['PATH'] ?? '').split(delimiter)) {
    if (!d) continue;
    const p = join(d, name);
    try {
      accessSync(p, constants.X_OK);
      return realpathSync(p);
    } catch {
      // Not in this directory.
    }
  }
  return undefined;
}

const clip = (s: string, n = 600): string => (s.length > n ? `${s.slice(0, n)}…` : s);

/** Shared state of one `--cli` run. */
class Recorder {
  readonly tree: CliTree;
  readonly impBin: string;
  readonly repoRoot: string;
  readonly reached = new Map<string, Set<string>>();
  readonly findings = new Map<string, CliFinding>();
  commandsRun = 0;

  constructor(tree: CliTree, impBin: string, repoRoot: string) {
    this.tree = tree;
    this.impBin = impBin;
    this.repoRoot = repoRoot;
  }

  credit(items: readonly string[], scenario: string): void {
    for (const id of items) {
      const s = this.reached.get(id) ?? new Set<string>();
      s.add(scenario);
      this.reached.set(id, s);
    }
  }

  find(kind: string, where: string, detail: string, argv: readonly string[]): void {
    const key = `${kind}|${where}`;
    if (!this.findings.has(key)) this.findings.set(key, {key, kind, where, detail, argv});
  }

  /** Checks that hold for every command, whatever it does. */
  universal(r: RunResult, where: string): void {
    const all = `${r.out}\n${r.err}`;
    if (/panicked at|RUST_BACKTRACE/.test(all)) this.find('crash', where, clip(r.err), r.argv);
    if (ANSI.test(all)) this.find('color_codes', where, 'Color codes in output that is not a terminal.', r.argv);
    if (all.includes(CANARY)) this.find('leaked_secret', where, 'A secret value was printed.', r.argv);
    const json = r.argv.includes('--json') && !r.argv.includes('--');
    if (json && r.code === 0 && r.out.trim() !== '' && r.json === undefined) {
      this.find('bad_json', where, `--json printed something that is not JSON: ${clip(r.out, 200)}`, r.argv);
    }
  }
}

function parseJson(out: string): unknown {
  const t = out.trim();
  if (!t) return undefined;
  try {
    return JSON.parse(t) as unknown;
  } catch {
    // JSON Lines is the other accepted form.
  }
  try {
    return t.split('\n').map((l) => JSON.parse(l) as unknown);
  } catch {
    return undefined;
  }
}

/** Throwaway home, stubbed host tools, and the commands a scenario runs in it. */
export class Box {
  readonly dir: string;
  readonly home: string;
  readonly cfg: string;
  readonly state: string;
  readonly data: string;
  readonly bin: string;
  readonly work: string;
  readonly repoRoot: string;
  readonly impBin: string;
  /** Secret value to hand to commands; seeing it in any output is a finding. */
  readonly secret: string = CANARY;
  private readonly rec: Recorder;
  private readonly label: string;
  private readonly rewrite: (argv: readonly string[]) => readonly string[];
  private readonly running = new Set<Running>();
  private readonly after: Array<() => void | Promise<void>> = [];

  constructor(rec: Recorder, label: string, rewrite: (argv: readonly string[]) => readonly string[]) {
    this.rec = rec;
    this.label = label;
    this.rewrite = rewrite;
    this.repoRoot = rec.repoRoot;
    this.impBin = rec.impBin;
    // Unix socket paths are limited to about 100 bytes, so keep this short.
    this.dir = realpathSync(mkdtempSync(join(tmpdir(), 'ic-')));
    const sub = (n: string): string => {
      const d = join(this.dir, n);
      mkdirSync(d, {recursive: true, mode: 0o700});
      return d;
    };
    this.home = sub('home');
    this.cfg = sub('cfg');
    this.state = sub('state');
    this.data = sub('data');
    this.bin = sub('bin');
    this.work = sub('work');
    for (const t of REAL_TOOLS) {
      const p = which(t);
      if (p) symlinkSync(p, join(this.bin, t));
    }
    for (const t of STUBBED_TOOLS) this.stub(t, 'exit 0');
  }

  /** Path of a file in the scenario's working directory. */
  path(...parts: string[]): string {
    return join(this.work, ...parts);
  }

  /** Writes a file (creating directories) and returns its path. */
  write(rel: string, body: string, mode = 0o600): string {
    const p = rel.startsWith('/') ? rel : this.path(rel);
    mkdirSync(dirname(p), {recursive: true});
    writeFileSync(p, body, {mode});
    chmodSync(p, mode);
    return p;
  }

  /** Replaces a host tool with a script that records each call. */
  stub(name: string, body: string): void {
    const p = join(this.bin, name);
    rmSync(p, {force: true});
    writeFileSync(p, `#!/bin/sh\nprintf '%s\\n' "${name} $*" >> '${join(this.dir, 'calls.log')}'\n${body}\n`, {mode: 0o755});
  }

  /** Makes a real host tool available, returning false when it is missing. */
  allow(name: string): boolean {
    const p = which(name);
    if (!p) return false;
    rmSync(join(this.bin, name), {force: true});
    symlinkSync(p, join(this.bin, name));
    return true;
  }

  /** Calls made to stubbed host tools so far. */
  calls(): string {
    const p = join(this.dir, 'calls.log');
    return existsSync(p) ? readFileSync(p, 'utf8') : '';
  }

  /** Registers cleanup that runs when the scenario ends. */
  defer(fn: () => void | Promise<void>): void {
    this.after.push(fn);
  }

  env(extra: Readonly<Record<string, string>> = {}): Record<string, string> {
    return {
      HOME: this.home,
      XDG_CONFIG_HOME: this.cfg,
      XDG_STATE_HOME: this.state,
      XDG_DATA_HOME: this.data,
      TMPDIR: this.work,
      PATH: this.bin,
      USER: 'tester',
      LANG: 'C.UTF-8',
      // No command may reach the network or the host's Tailscale.
      HTTPS_PROXY: 'http://127.0.0.1:9',
      HTTP_PROXY: 'http://127.0.0.1:9',
      NO_PROXY: '127.0.0.1,localhost',
      IMP_TAILSCALE_APP: join(this.dir, 'no-tailscale.app'),
      IMP_TAILSCALE_BIN_DIRS: '',
      IMP_TAILSCALE_SOCKETS: '',
      IMP_TAILSCALE_INSTALL_URL: 'http://127.0.0.1:9/install.sh',
      ...extra,
    };
  }

  private launch(argv: readonly string[], e: Expect): {proc: ChildProcess; out: () => string; err: () => string} {
    this.rec.commandsRun += 1;
    const proc = spawn(this.impBin, [...argv], {
      cwd: e.cwd ?? this.work,
      env: this.env(e.env),
      stdio: [e.stdin === undefined ? 'ignore' : 'pipe', 'pipe', 'pipe'],
      detached: true,
    });
    const out: Uint8Array[] = [];
    const err: Uint8Array[] = [];
    proc.stdout!.on('data', (c: Uint8Array) => out.push(c));
    proc.stderr!.on('data', (c: Uint8Array) => err.push(c));
    if (e.stdin !== undefined) {
      proc.stdin!.on('error', () => undefined);
      proc.stdin!.end(e.stdin);
    }
    const text = (b: Uint8Array[]): string => Buffer.concat(b).toString('utf8');
    return {proc, out: () => text(out), err: () => text(err)};
  }

  private where(argv: readonly string[]): string {
    return `${this.label}: imp ${argv.map((a) => a.replaceAll(this.dir, '~')).join(' ')}`.replace(/\b\d{4,}\b/g, '#').slice(0, 220);
  }

  /**
   * Runs `imp` to completion. When the result matches `e`, every option used
   * counts as run; when it does not, the mismatch is a finding.
   */
  async run(args: readonly string[], e: Expect = {}): Promise<RunResult> {
    const argv = this.rewrite(args);
    const where = this.where(argv);
    const used = resolveArgv(this.rec.tree, argv);
    if (used.error) this.rec.find('unknown_usage', where, used.error, argv);
    const {proc, out, err} = this.launch(argv, e);
    const limit = e.timeoutMs ?? 60_000;
    let timedOut = false;
    const code = await new Promise<number | null>((ok) => {
      const kill = setTimeout(() => {
        timedOut = true;
        killGroup(proc, 'SIGKILL');
      }, limit);
      const done = (c: number | null): void => {
        clearTimeout(kill);
        ok(c);
      };
      proc.once('error', () => done(null));
      // A detached grandchild may keep the pipes open, so do not wait for 'close' alone.
      proc.once('exit', (c) => {
        const t = setTimeout(() => done(c), 300);
        proc.once('close', () => {
          clearTimeout(t);
          done(c);
        });
      });
    });
    const stdout = out();
    const r: RunResult = {argv, code, out: stdout, err: err(), json: parseJson(stdout)};
    this.rec.universal(r, where);
    const want = e.code ?? 0;
    const bad: string[] = [];
    if (timedOut) bad.push(`still running after ${limit} ms`);
    else if (code !== want) bad.push(`exit ${String(code)}, expected ${want}`);
    if (e.out && !e.out.test(r.out)) bad.push(`stdout does not match ${String(e.out)}`);
    if (e.err && !e.err.test(r.err)) bad.push(`stderr does not match ${String(e.err)}`);
    const test = (label: string, fn: () => unknown): void => {
      try {
        const v = fn();
        if (typeof v === 'string' && v) bad.push(v);
        else if (!v) bad.push(`${label} check failed`);
      } catch (x: unknown) {
        bad.push(`${label} check threw: ${x instanceof Error ? x.message : String(x)}`);
      }
    };
    if (bad.length === 0 && e.json) {
      if (r.json === undefined) bad.push('stdout is not JSON');
      else test('json', () => e.json!(r.json));
    }
    if (bad.length === 0 && e.check) test('result', () => e.check!(r));
    if (bad.length > 0) {
      this.rec.find('wrong_result', where, `${bad.join('; ')}\nstdout: ${clip(r.out)}\nstderr: ${clip(r.err)}`, argv);
    } else if (want === 0 || e.counts) {
      this.rec.credit(used.items, this.label);
    }
    return r;
  }

  /**
   * Starts a long-running command and waits for it to be ready: an HTTP URL
   * that answers below 500, output matching a pattern, or a
   * file (such as a socket) that exists.
   */
  async start(args: readonly string[], ready: {url?: string; text?: RegExp; file?: string}, e: Expect = {}): Promise<Running> {
    const argv = this.rewrite(args);
    const where = this.where(argv);
    const used = resolveArgv(this.rec.tree, argv);
    if (used.error) this.rec.find('unknown_usage', where, used.error, argv);
    const {proc, out, err} = this.launch(argv, e);
    const until = Date.now() + (e.timeoutMs ?? 60_000);
    let ok = false;
    while (!ok && proc.exitCode === null && proc.signalCode === null && Date.now() < until) {
      if (ready.url) {
        try {
          const res = await fetch(ready.url, {signal: AbortSignal.timeout(2000)});
          await res.arrayBuffer();
          ok = res.status < 500;
        } catch {
          // Not listening yet.
        }
      }
      if (ready.file) ok = existsSync(ready.file);
      if (ready.text) ok = ready.text.test(`${out()}\n${err()}`);
      if (!ok) await new Promise((r) => setTimeout(r, 50));
    }
    const running: Running = {
      proc,
      out,
      err,
      stop: async () => {
        this.running.delete(running);
        if (proc.exitCode === null && proc.signalCode === null) {
          const gone = new Promise<void>((r) => proc.once('exit', () => r()));
          proc.kill('SIGTERM');
          const timer = setTimeout(() => {
            this.rec.find('ignores_stop', where, 'Still running 15 s after SIGTERM.', argv);
            killGroup(proc, 'SIGKILL');
          }, 15_000);
          await gone;
          clearTimeout(timer);
        }
        this.rec.universal({argv: argv.filter((a) => a !== '--json'), code: proc.exitCode, out: out(), err: err(), json: undefined}, where);
        return proc.exitCode;
      },
    };
    this.running.add(running);
    if (ok) this.rec.credit(used.items, this.label);
    else {
      this.rec.find('wrong_result', where, `did not become ready (exit ${String(proc.exitCode)})\nstdout: ${clip(out())}\nstderr: ${clip(err())}`, argv);
    }
    return running;
  }

  /** Records a failed expectation that is not about one command's output. */
  check(what: string, pass: unknown, detail = ''): void {
    if (!pass) this.rec.find('wrong_result', `${this.label}: ${what}`, detail || what, []);
  }

  /** Stops everything the scenario started and deletes its home. */
  async dispose(): Promise<void> {
    for (const r of [...this.running]) await r.stop();
    for (const fn of this.after.reverse()) {
      try {
        await fn();
      } catch {
        // Cleanup is best effort; the process sweep below catches leftovers.
      }
    }
    killByPath(this.dir);
    rmSync(this.dir, {recursive: true, force: true, maxRetries: 10, retryDelay: 100});
  }
}

function killGroup(proc: ChildProcess, sig: NodeJS.Signals): void {
  try {
    if (proc.pid !== undefined) process.kill(-proc.pid, sig);
  } catch {
    proc.kill(sig);
  }
}

/** Kills background processes whose command line names the throwaway home. */
function killByPath(dir: string): void {
  const res = spawnSync('ps', ['-axo', 'pid=,command='], {encoding: 'utf8', maxBuffer: 16 << 20});
  for (const line of (res.stdout ?? '').split('\n')) {
    const m = /^\s*(\d+)\s+(.*)$/.exec(line);
    if (m && m[2]!.includes(`${dir}/`) && Number(m[1]) !== process.pid) {
      try {
        process.kill(Number(m[1]), 'SIGKILL');
      } catch {
        // Already gone.
      }
    }
  }
}

async function pool<T>(jobs: number, xs: readonly T[], fn: (x: T) => Promise<void>): Promise<void> {
  let next = 0;
  await Promise.all(
    Array.from({length: Math.min(jobs, xs.length)}, async () => {
      while (next < xs.length) await fn(xs[next++]!);
    }),
  );
}

/** Words that select `cmd`, without the program name. */
const words = (cmd: TreeCommand): string[] => cmd.path.split(' ').slice(1);

/**
 * Checks every command and option the same way: help works and lists it, a
 * description exists, aliases are accepted, and bad input is refused with exit
 * code 2, in text and as structured JSON.
 */
async function probe(rec: Recorder, jobs: number): Promise<number> {
  const box = new Box(rec, 'probe', (a) => a);
  let count = 0;
  const spawnImp = (argv: readonly string[]): Promise<RunResult> =>
    new Promise((ok) => {
      count += 1;
      const p = spawn(rec.impBin, [...argv], {cwd: box.work, env: box.env(), stdio: ['ignore', 'pipe', 'pipe']});
      let out = '';
      let err = '';
      p.stdout.on('data', (c: Uint8Array) => (out += Buffer.from(c).toString('utf8')));
      p.stderr.on('data', (c: Uint8Array) => (err += Buffer.from(c).toString('utf8')));
      const t = setTimeout(() => p.kill('SIGKILL'), 20_000);
      p.once('close', (code) => {
        clearTimeout(t);
        ok({argv, code, out, err, json: parseJson(out)});
      });
    });
  const check = async (argv: readonly string[], where: string, code: number, test: (r: RunResult) => string | undefined): Promise<void> => {
    const r = await spawnImp(argv);
    rec.universal(r, where);
    const why = r.code === code ? test(r) : `exit ${String(r.code)}, expected ${code}`;
    if (why) rec.find('usage', where, `${why}\nstdout: ${clip(r.out, 300)}\nstderr: ${clip(r.err, 300)}`, argv);
  };
  const BOGUS = '--no-such-option';
  const work: Array<() => Promise<void>> = [];
  for (const c of rec.tree.commands) {
    const w = words(c);
    if (!c.about) rec.find('missing_help', c.path, 'The command has no description.', w);
    for (const a of c.args) {
      if (!a.help) rec.find('missing_help', `${c.path} ${argName(a)}`, 'The argument has no description.', w);
    }
    work.push(() =>
      check([...w, '--help'], `${c.path} --help`, 0, (r) => {
        const missing = c.args.filter((a) => !a.hidden && a.long && !r.out.includes(`--${a.long}`)).map(argName);
        return missing.length > 0 ? `help does not mention ${missing.join(', ')}` : undefined;
      }),
    );
    work.push(() =>
      check([...w, BOGUS], `${c.path} with an unknown option`, 2, (r) => (r.err.includes(BOGUS) ? undefined : 'the error does not name the option')),
    );
    work.push(() =>
      check(['--agent', ...w, BOGUS], `${c.path} with an unknown option, as JSON`, 2, (r) => {
        const v = parseJson(r.err) as {schema?: string; exit_code?: number} | undefined;
        return v?.schema === 'imp.error@v1' && v.exit_code === 2 ? undefined : 'stderr is not one imp.error@v1 object';
      }),
    );
    const required = c.args.filter((a) => a.required);
    if (required.length > 0) {
      work.push(() =>
        check(w, `${c.path} without its required arguments`, 2, (r) => (/required/.test(r.err) ? undefined : 'the error does not say what is missing')),
      );
    }
    for (const a of c.args) {
      if (a.positional) continue;
      const where = `${c.path} ${argName(a)}`;
      for (const alias of a.aliases) {
        const argv = [...w, `--${alias}${a.takes_value ? `=${a.values[0] ?? '1'}` : ''}`, BOGUS];
        // Clap stops at the first unknown option, so it must name BOGUS, not the alias.
        work.push(() =>
          check(argv, `${c.path} --${alias}`, 2, (r) => (r.err.includes(BOGUS) ? undefined : `the alias for --${a.long} is not accepted`)),
        );
      }
      if (a.takes_value && !a.value_optional) {
        work.push(() =>
          check([...w, argName(a)], `${where} without a value`, 2, (r) => (/value is required|equal sign/.test(r.err) ? undefined : 'the error does not ask for a value')),
        );
      }
      if (a.values.length > 0) {
        work.push(() =>
          check([...w, `${argName(a)}=no-such-value`], `${where} with a bad value`, 2, (r) =>
            r.err.includes('possible values') || a.values.every((v) => r.err.includes(v)) ? undefined : 'the error does not list the accepted values',
          ),
        );
      }
    }
  }
  await pool(jobs * 2, work, (f) => f());
  await box.dispose();
  return count;
}

/** Ways the same command can also be typed; scenarios are repeated through each. */
const REWRITES: ReadonlyArray<{readonly name: string; readonly apply: (argv: readonly string[], top: number) => readonly string[] | undefined}> = [
  {
    // `imp serve state|ui|agent` is the older spelling of `imp state|ui|agent`.
    name: 'serve',
    apply: (argv, top) =>
      ['state', 'ui', 'agent'].includes(argv[top] ?? '') ? [...argv.slice(0, top), 'serve', ...argv.slice(top)] : undefined,
  },
  {
    // `imp mcp` is the short spelling of `imp agent mcp`.
    name: 'mcp',
    apply: (argv, top) => (argv[top] === 'agent' && argv[top + 1] === 'mcp' ? [...argv.slice(0, top), ...argv.slice(top + 1)] : undefined),
  },
];

/** Options of one `--cli` run. */
export interface RunCliMapOptions {
  readonly repoRoot: string;
  readonly impBin: string;
  readonly jobs?: number;
  readonly filter?: string;
  /** Scenarios to run (default: map_cli_scenarios.ts). */
  readonly scenarios?: readonly Scenario[];
}

/** Runs every scenario and probe and reports what was reached and what broke. */
export async function runCliMap(o: RunCliMapOptions): Promise<CliReport> {
  const tree = readCliTree(o.impBin);
  const rec = new Recorder(tree, o.impBin, o.repoRoot);
  const all = o.scenarios ?? (await import('./map_cli_scenarios.ts')).SCENARIOS;
  const terms = (o.filter ?? '').split(',').map((t) => t.trim()).filter(Boolean);
  const chosen = all.filter((s) => terms.length === 0 || terms.some((t) => s.name.includes(t)));
  if (chosen.length === 0) throw new Error(`no command-line scenario matches '${o.filter ?? ''}'`);
  const jobs = o.jobs ?? 4;
  let ran = 0;

  const runOne = async (s: Scenario, rewrite?: (typeof REWRITES)[number]): Promise<boolean> => {
    const label = rewrite ? `${s.name} (${rewrite.name})` : s.name;
    let changed = false;
    const box = new Box(rec, label, (argv) => {
      const top = resolveArgv(tree, argv).top;
      for (const r of REWRITES) {
        const next = r.apply(argv, top);
        if (next && !rewrite) rewritable.add(r.name);
        if (next && rewrite === r) {
          changed = true;
          return next;
        }
      }
      return argv;
    });
    const rewritable = new Set<string>();
    try {
      ran += 1;
      await s.run(box);
    } catch (e: unknown) {
      rec.find('wrong_result', `${label}: stopped early`, e instanceof Error ? (e.stack ?? e.message) : String(e), []);
    } finally {
      await box.dispose();
    }
    if (!rewrite) {
      for (const r of REWRITES) if (rewritable.has(r.name)) await runOne(s, r);
    }
    return changed;
  };

  await pool(jobs, chosen, async (s) => {
    const why = s.skip?.();
    if (why) rec.find('skipped', s.name, why, []);
    else await runOne(s);
  });
  const probes = terms.length === 0 ? await probe(rec, jobs) : 0;

  return {
    schema_version: 1,
    version: tree.version,
    items: cliItems(tree).map((i) => {
      const s = [...(rec.reached.get(i.id) ?? [])].sort();
      return {...i, status: s.length > 0 ? 'run' : 'not_run', scenarios: s};
    }),
    findings: [...rec.findings.values()].sort((a, b) => (a.key < b.key ? -1 : a.key > b.key ? 1 : 0)),
    scenarios: ran,
    commands_run: rec.commandsRun,
    probes,
  };
}

/** Lists what fails the `--cli --check` gate. */
export function checkCli(report: CliReport, baseline: CliBaseline = EMPTY_BASELINE): string[] {
  const out: string[] = [];
  const byId = new Map(report.items.map((i) => [i.id, i]));
  for (const i of report.items) {
    if (i.status === 'not_run' && !(i.id in baseline.not_run)) {
      out.push(`never run: ${i.id} (add it to a scenario in tools/verify/map_cli_scenarios.ts)`);
    }
  }
  for (const id of Object.keys(baseline.not_run)) {
    const i = byId.get(id);
    if (!i) out.push(`map_baseline.json lists '${id}' under cli.not_run, but imp has no such item`);
    else if (i.status === 'run') out.push(`map_baseline.json lists '${id}' under cli.not_run, but it was run; remove the entry`);
  }
  for (const [k, v] of [...Object.entries(baseline.not_run), ...Object.entries(baseline.accepted)]) {
    if (!v.trim()) out.push(`map_baseline.json needs a reason for '${k}'`);
  }
  const seen = new Set(report.findings.map((f) => f.key));
  for (const k of Object.keys(baseline.accepted)) {
    if (!seen.has(k)) out.push(`map_baseline.json accepts '${k}' under cli.accepted, but it no longer happens; remove the entry`);
  }
  for (const f of report.findings) {
    if (!(f.key in baseline.accepted)) out.push(`${f.kind}: ${f.where}: ${f.detail.split('\n').join(' | ')}`);
  }
  return out;
}

/** Renders cli.md. */
export function formatCliMarkdown(report: CliReport, baseline: CliBaseline = EMPTY_BASELINE): string {
  const run = report.items.filter((i) => i.status === 'run').length;
  const kinds: ReadonlyArray<readonly [CliItem['kind'], string]> = [
    ['command', 'Commands'],
    ['option', 'Options'],
    ['argument', 'Arguments'],
    ['value', 'Listed values'],
  ];
  const lines = [
    `# imp command line (${report.version})`,
    '',
    `Ran ${run} of ${report.items.length} items with ${report.commands_run} commands in ${report.scenarios} scenarios, plus ${report.probes} help and bad-input probes.`,
    '',
    '| | Run | Total |',
    '|---|---|---|',
    ...kinds.map(([k, label]) => {
      const xs = report.items.filter((i) => i.kind === k);
      return `| ${label} | ${xs.filter((i) => i.status === 'run').length} | ${xs.length} |`;
    }),
    '',
    `## Findings (${report.findings.length})`,
    '',
  ];
  for (const f of report.findings) {
    const why = baseline.accepted[f.key];
    lines.push(`- **${f.kind}** ${f.where}${why ? ` (accepted: ${why})` : ''}`, '', '  ```', ...f.detail.split('\n').map((l) => `  ${l}`), '  ```', '');
  }
  if (report.findings.length === 0) lines.push('None.', '');
  const missed = report.items.filter((i) => i.status === 'not_run');
  lines.push(`## Not run (${missed.length})`, '');
  for (const i of missed) lines.push(`- \`${i.id}\`${baseline.not_run[i.id] ? `: ${baseline.not_run[i.id]}` : ''}`);
  lines.push('', '## Every command', '');
  for (const c of report.items.filter((i) => i.kind === 'command')) {
    const own = report.items.filter((i) => i.command === c.id && i.kind !== 'command');
    lines.push(`### \`${c.id}\`${c.hidden ? ' (hidden)' : ''}`, '', c.help, '');
    for (const i of own) lines.push(`- ${i.status === 'run' ? '✓' : '✗'} \`${i.id.slice(c.id.length + 1)}\` ${i.help}`);
    lines.push('');
  }
  return lines.join('\n');
}
