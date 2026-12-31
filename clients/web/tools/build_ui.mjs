#!/usr/bin/env node
// Node entry point for deterministic Impromptu frontend builds and dist/ digest checks.
// Delegates compilation, CEM generation, and asset_manifest.json packing to
// clients/web/scripts/build_frontend.sh so there is a single canonical frontend build pipeline.

import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, lstatSync, readdirSync, readFileSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const SCRIPT_DIR = dirname(fileURLToPath(import.meta.url));
let root = resolve(SCRIPT_DIR, '..', '..', '..');
let checkOnly = false;
let noCheck = false;
let verifyDeterministic = false;
let jsonOut = false;

const argv = process.argv.slice(2);
for (let i = 0; i < argv.length; i += 1) {
  const arg = argv[i];
  if (arg === '--root') {
    const next = argv[i + 1];
    if (!next) {
      process.stderr.write('build_ui.mjs: --root requires a directory\n');
      process.exit(2);
    }
    root = resolve(next);
    i += 1;
  } else if (arg === '--check') {
    checkOnly = true;
  } else if (arg === '--no-check') {
    noCheck = true;
  } else if (arg === '--verify-deterministic') {
    verifyDeterministic = true;
  } else if (arg === '--json') {
    jsonOut = true;
  } else if (arg === '-h' || arg === '--help') {
    process.stdout.write(
      'Usage: node clients/web/tools/build_ui.mjs [--root <DIR>] [--check] [--no-check] [--verify-deterministic] [--json]\n',
    );
    process.exit(0);
  } else {
    process.stderr.write(`build_ui.mjs: unknown option: ${arg}\n`);
    process.exit(2);
  }
}

function collectDistFiles(dir, out) {
  if (!existsSync(dir)) return;
  const st = lstatSync(dir);
  if (st.isSymbolicLink()) {
    throw new Error(`refusing symlinked dist directory: ${dir}`);
  }
  if (!st.isDirectory()) return;
  const names = readdirSync(dir).sort();
  for (const name of names) {
    if (name.startsWith('.')) continue;
    const full = join(dir, name);
    const fst = lstatSync(full);
    if (fst.isSymbolicLink()) {
      throw new Error(`refusing symlinked dist entry: ${full}`);
    }
    if (fst.isDirectory()) {
      collectDistFiles(full, out);
    } else if (fst.isFile()) {
      out.push(full);
    }
  }
}

function computeDistDigest(repoRoot) {
  const files = [];
  collectDistFiles(join(repoRoot, 'clients', 'web', 'dist'), files);
  for (const sub of ['theme', 'core', 'components', 'sdk', 'gallery']) {
    collectDistFiles(join(repoRoot, 'clients', 'web', sub, 'dist'), files);
  }
  const coreDir = join(repoRoot, 'clients', 'web', 'core');
  if (existsSync(coreDir) && lstatSync(coreDir).isDirectory()) {
    for (const name of readdirSync(coreDir).sort()) {
      if (name === 'dist' || name === 'tests' || name.startsWith('.')) continue;
      collectDistFiles(join(coreDir, name, 'dist'), files);
    }
  }
  collectDistFiles(join(repoRoot, 'agent', 'ui', 'dist'), files);
  const pluginsDir = join(repoRoot, 'packages');
  if (existsSync(pluginsDir) && lstatSync(pluginsDir).isDirectory()) {
    for (const name of readdirSync(pluginsDir).sort()) {
      if (name.startsWith('.')) continue;
      collectDistFiles(join(pluginsDir, name, 'ui', 'dist'), files);
    }
  }
  const rels = files
    .map((fp) => ({ rel: relative(repoRoot, fp).split('\\').join('/'), fp }))
    .sort((a, b) => (a.rel < b.rel ? -1 : a.rel > b.rel ? 1 : 0));
  const hasher = createHash('sha256');
  for (const { rel, fp } of rels) {
    const data = readFileSync(fp);
    const sha = createHash('sha256').update(data).digest('hex');
    hasher.update(`${rel}\0${data.length}\0${sha}\n`);
  }
  return { distSha256: hasher.digest('hex'), fileCount: rels.length };
}

function runBuildFrontend(isCheck) {
  const script = join(root, 'clients', 'web', 'scripts', 'build_frontend.sh');
  if (!existsSync(script)) {
    throw new Error(`missing frontend build script: ${script}`);
  }
  const args = [script, '--root', root];
  if (isCheck) args.push('--check');
  if (noCheck) args.push('--no-check');
  const env = { ...process.env, PYTHONDONTWRITEBYTECODE: '1' };
  if (!env.NODE_BIN) env.NODE_BIN = process.execPath;
  const nodeDir = dirname(resolve(env.NODE_BIN));
  const pathSep = process.platform === 'win32' ? ';' : ':';
  env.PATH = env.PATH ? `${nodeDir}${pathSep}${env.PATH}` : nodeDir;
  const res = spawnSync('bash', args, {
    cwd: root,
    env,
    encoding: 'utf8',
    stdio: jsonOut ? ['ignore', 'pipe', 'pipe'] : 'inherit',
  });
  if (res.error) throw res.error;
  if (res.status !== 0) {
    if (jsonOut) {
      if (res.stdout) process.stderr.write(res.stdout);
      if (res.stderr) process.stderr.write(res.stderr);
    }
    process.exit(res.status ?? 1);
  }
}

const t0 = Date.now();
try {
  runBuildFrontend(checkOnly);
  const first = computeDistDigest(root);
  if (verifyDeterministic && !checkOnly) {
    runBuildFrontend(true);
    const second = computeDistDigest(root);
    if (second.distSha256 !== first.distSha256) {
      throw new Error(
        `non-deterministic dist/ digest: ${first.distSha256} !== ${second.distSha256}`,
      );
    }
  }
  const payload = {
    ok: true,
    mode: checkOnly ? 'check' : 'build',
    no_check: noCheck,
    verified_deterministic: checkOnly || verifyDeterministic,
    dist_sha256: first.distSha256,
    file_count: first.fileCount,
    elapsed_ms: Date.now() - t0,
  };
  if (jsonOut) {
    process.stdout.write(`${JSON.stringify(payload)}\n`);
  } else {
    process.stdout.write(
      `build_ui OK: mode=${payload.mode} files=${payload.file_count} dist_sha256=${payload.dist_sha256} (${payload.elapsed_ms}ms)\n`,
    );
  }
} catch (err) {
  const msg = err instanceof Error ? err.message : String(err);
  process.stderr.write(`build_ui.mjs: ${msg}\n`);
  process.exit(1);
}
