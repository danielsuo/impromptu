#!/usr/bin/env node
// Automatic code + optional live-DOM map extractor, test-coverage hole
// finder, and downstream runner (--affected, --screenshots, --checklist).
//
// Usage:
//   ./tools/verify/map.sh extract  [--scope <dir>] [--out <dir>] [--live]
//   ./tools/verify/map.sh coverage [--scope <dir>] [--out <dir>] [--holes]
//   ./tools/verify/map.sh coverage --affected [<base-ref>] [--files a,b] [--checklist]
//   ./tools/verify/map.sh extract  --screenshots --out <dir> [--filter tasks,chat]
//
// Runtime: Node.js >= 22.18 (native erasable TypeScript; zero enum, namespace,
// or parameter properties).

import {spawnSync} from 'node:child_process';
import {existsSync, mkdirSync, readFileSync, writeFileSync} from 'node:fs';
import {dirname, join, relative, resolve} from 'node:path';
import {fileURLToPath, pathToFileURL} from 'node:url';

import {
  buildChecklist,
  buildCoverageReportFromItems,
  type CoverageReport,
  evaluateCoverage,
  filterAffectedMap,
  formatChecklistMarkdown,
  formatCoverageHolesMarkdown,
  normalizeChangedFiles,
} from './map_coverage.ts';
import {
  cmpStr,
  extractSurface,
  type MapReport,
  toPosix,
} from './map_extract.ts';

import type {CliBaseline, CliMap, CliReport} from './map_cli.ts';
import type {ExploreBaseline} from './map_explore.ts';

export * from './map_extract.ts';
export * from './map_coverage.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const DEFAULT_REPO_ROOT = resolve(HERE, '..', '..');

/** Validated command-line options for map.ts. */
export interface CliOptions {
  readonly command: 'extract' | 'coverage';
  readonly root: string;
  readonly scope?: string;
  readonly outDir?: string;
  readonly tscPath?: string;
  readonly holes: boolean;
  readonly maxHoles: number;
  readonly failOnHoles: boolean;
  readonly affected: boolean;
  readonly affectedBase?: string;
  readonly files: readonly string[];
  readonly checklist: boolean;
  readonly format: 'both' | 'json' | 'md';
  readonly live: boolean;
  readonly liveMode?: 'seeded' | 'imp' | 'url';
  readonly impBin?: string;
  readonly baseUrl?: string;
  readonly screenshots: boolean;
  readonly explore: boolean;
  readonly check: boolean;
  readonly cli: boolean;
  readonly updateBaseline: boolean;
  readonly jobs?: number;
  readonly maxDepth?: number;
  readonly maxSteps?: number;
  readonly filter?: string;
  readonly viewports?: string;
  readonly scheme: 'dark' | 'light';
  readonly timeoutMs?: number;
  readonly help: boolean;
}

const USAGE = `Usage: map.sh [extract|coverage] [OPTIONS]

Code-as-source-of-truth extractor for Views, Modals/Overlays, HTTP/RPC Endpoints,
and UI User Actions, plus direct test-coverage hole finding and downstream
--affected, --screenshots, and --checklist runners.

Commands:
  extract                 Extract deterministic map.json (default unless
                          --holes, --affected, or --checklist is passed)
  coverage                Extract + evaluate direct test coverage, emitting
                          map.json, coverage.json, and coverage_holes.md

Options:
  --root <dir>            Repository root (default: parent of tools/verify/)
  --scope <dir>           Restrict extraction to a subdirectory (e.g.
                          packages/permissions) or an external project directory
  --out <dir>             Output directory for generated JSON/Markdown/PNGs
                          (required for --screenshots; prints to stdout if unset)
  --tsc <path>            Explicit path to tsc (overrides TSC_BIN / PATH)
  --holes                 Evaluate coverage and print ranked holes summary
  --max-holes <n>         Max holes shown in Markdown output (default: 200; 0=all)
  --fail-on-holes         Exit 1 when one or more uncovered holes remain
  --affected [<ref>]      Filter to items affected by changed files (uses --files,
                          IMP_CHANGED_FILES, git diff <ref>, or jj diff)
  --files <paths>         Comma-separated changed file paths (repeatable; implies
                          --affected)
  --checklist             Emit agent-ready verification checklist (checklist.json
                          and checklist.md)
  --format <json|md|both> Output format for stdout / --checklist (default: both)
  --live                  Augment map.json with live headless Chrome CDP
                          DOM + Shadow DOM crawl
  --live-mode <mode>      Host mode for --live/--screenshots: seeded (default),
                          imp (boots real 'imp serve ui'), or url
  --imp-bin <path>        Path to 'imp' binary (implies --live-mode imp)
  --url <base-url>        Connect to an already-running server (implies url mode)
  --screenshots           Capture PNGs + browsable index.html gallery directly
                          from extracted Views/Modals (requires --out <dir>)
  --explore               Operate every control, menu, dialog, and tab in the
                          seeded app with real input; writes explore.json,
                          explore.md, and explore.html (requires --out <dir>)
  --check                 Run --explore, then fail on lost reach, on rendered
                          controls the map does not list, and on findings that
                          are not accepted in tools/verify/map_baseline.json
  --cli                   Run every 'imp' command and option in throwaway homes
                          and report what was not run or went wrong; writes
                          cli.json and cli.md with --out. With --check and
                          without --explore, checks only the command line
  --update-baseline       Run --explore, then raise or lower the reach baseline
                          for these viewports (accepted findings are edited by hand)
  --jobs <n>              Parallel browsers for --explore (default: 4)
  --max-depth <n>         Longest interaction chain for --explore (default: 4)
  --max-steps <n>         Interaction budget for --explore (default: 4000)
  --filter <terms>        Comma-separated substring filter for --live, --screenshots,
                          --explore, and --cli scenario names
  --viewports <list>      Comma-separated WxH list (default: 1280x800,390x844)
  --scheme <dark|light>   Color scheme for CDP capture (default: dark)
  --timeout-ms <ms>       Per-view CDP navigation timeout (default: 15000)
  -h, --help              Show this help message
`;

/** Parses CLI arguments strictly, failing closed on unknown or invalid flags. */
export function parseCliArgs(argv: readonly string[]): CliOptions {
  let explicitCmd: 'extract' | 'coverage' | undefined;
  let root = DEFAULT_REPO_ROOT;
  let scope: string | undefined;
  let outDir: string | undefined;
  let tscPath: string | undefined;
  let holes = false;
  let maxHoles = 200;
  let failOnHoles = false;
  let affected = false;
  let affectedBase: string | undefined;
  const files: string[] = [];
  let checklist = false;
  let format: 'both' | 'json' | 'md' = 'both';
  let live = false;
  let liveMode: 'seeded' | 'imp' | 'url' | undefined;
  let impBin: string | undefined;
  let baseUrl: string | undefined;
  let screenshots = false;
  let explore = false;
  let check = false;
  let cli = false;
  let updateBaseline = false;
  const exploreLimits: {jobs?: number; maxDepth?: number; maxSteps?: number} = {};
  let filter: string | undefined;
  let viewports: string | undefined;
  let scheme: 'dark' | 'light' = 'dark';
  let timeoutMs: number | undefined;
  let help = false;

  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i]!;
    const next = (): string => {
      const v = argv[i + 1];
      if (v === undefined) throw new Error(`${a} requires a value`);
      i += 1;
      return v;
    };
    if (i === 0 && (a === 'extract' || a === 'coverage')) {
      explicitCmd = a;
    } else if (a === '--root') {
      root = resolve(next());
    } else if (a === '--scope') {
      scope = next();
    } else if (a === '--out') {
      outDir = resolve(next());
    } else if (a === '--tsc') {
      tscPath = next();
    } else if (a === '--holes') {
      holes = true;
    } else if (a === '--max-holes') {
      const raw = next();
      const n = Number(raw);
      if (raw.trim() === '' || !Number.isInteger(n) || n < 0) {
        throw new Error(`--max-holes must be a non-negative integer, got '${raw}'`);
      }
      maxHoles = n;
    } else if (a === '--fail-on-holes') {
      failOnHoles = true;
    } else if (a === '--affected') {
      affected = true;
      const peek = argv[i + 1];
      if (peek !== undefined && !peek.startsWith('-')) {
        affectedBase = peek;
        i += 1;
      }
    } else if (a === '--files') {
      affected = true;
      for (const part of next().split(/[,;\n]/)) {
        const t = part.trim();
        if (t) files.push(t);
      }
    } else if (a === '--checklist') {
      checklist = true;
    } else if (a === '--format') {
      const v = next();
      if (v !== 'json' && v !== 'md' && v !== 'both') {
        throw new Error(`--format must be json, md, or both, got '${v}'`);
      }
      format = v;
    } else if (a === '--live') {
      live = true;
    } else if (a === '--live-mode') {
      const v = next();
      if (v !== 'seeded' && v !== 'imp' && v !== 'url') {
        throw new Error(`--live-mode must be seeded, imp, or url, got '${v}'`);
      }
      liveMode = v;
    } else if (a === '--imp-bin') {
      impBin = next();
    } else if (a === '--url') {
      baseUrl = next();
    } else if (a === '--screenshots') {
      screenshots = true;
    } else if (a === '--explore') {
      explore = true;
    } else if (a === '--cli') {
      cli = true;
    } else if (a === '--check') {
      check = true;
    } else if (a === '--update-baseline') {
      explore = true;
      updateBaseline = true;
    } else if (a === '--jobs' || a === '--max-depth' || a === '--max-steps') {
      const raw = next();
      const n = Number(raw);
      if (!Number.isInteger(n) || n <= 0) throw new Error(`${a} must be a positive integer, got '${raw}'`);
      exploreLimits[a === '--jobs' ? 'jobs' : a === '--max-depth' ? 'maxDepth' : 'maxSteps'] = n;
    } else if (a === '--filter') {
      filter = next();
    } else if (a === '--viewports') {
      viewports = next();
    } else if (a === '--scheme') {
      const v = next();
      if (v !== 'dark' && v !== 'light') {
        throw new Error(`--scheme must be dark or light, got '${v}'`);
      }
      scheme = v;
    } else if (a === '--timeout-ms') {
      const raw = next();
      const n = Number(raw);
      if (!Number.isInteger(n) || n <= 0) {
        throw new Error(`--timeout-ms must be a positive integer, got '${raw}'`);
      }
      timeoutMs = n;
    } else if (a === '-h' || a === '--help') {
      help = true;
    } else {
      throw new Error(`Unknown argument: ${a}`);
    }
  }

  if (check && !cli) explore = true;
  if (screenshots && !outDir && !help) {
    throw new Error('--screenshots requires --out <dir>');
  }
  if (explore && !outDir && !help) {
    throw new Error('--explore requires --out <dir>');
  }
  if ((check || updateBaseline) && filter !== undefined && !help) {
    throw new Error('--check and --update-baseline need a full run, so they cannot be combined with --filter');
  }
  if (explore && baseUrl !== undefined && !help) {
    throw new Error('--explore operates every control, so it only runs on its own throwaway server');
  }
  if (liveMode === 'url' && !baseUrl && !help) {
    throw new Error('--live-mode url requires --url <base-url>');
  }
  if (baseUrl !== undefined && !help) {
    let parsed: URL;
    try {
      parsed = new URL(baseUrl);
    } catch {
      throw new Error(`--url must be a valid http: or https: URL, got '${baseUrl}'`);
    }
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
      throw new Error(`--url must use http: or https:, got '${parsed.protocol}'`);
    }
  }

  const command: 'extract' | 'coverage' =
    explicitCmd ?? (holes || checklist || affected || failOnHoles ? 'coverage' : 'extract');

  return {
    command,
    root,
    ...(scope !== undefined ? {scope} : {}),
    ...(outDir !== undefined ? {outDir} : {}),
    ...(tscPath !== undefined ? {tscPath} : {}),
    holes,
    maxHoles,
    failOnHoles,
    affected,
    ...(affectedBase !== undefined ? {affectedBase} : {}),
    files,
    checklist,
    format,
    live,
    ...(liveMode !== undefined ? {liveMode} : {}),
    ...(impBin !== undefined ? {impBin} : {}),
    ...(baseUrl !== undefined ? {baseUrl} : {}),
    screenshots,
    explore,
    check,
    cli,
    updateBaseline,
    ...exploreLimits,
    ...(filter !== undefined ? {filter} : {}),
    ...(viewports !== undefined ? {viewports} : {}),
    scheme,
    ...(timeoutMs !== undefined ? {timeoutMs} : {}),
    help,
  };
}

function findAncestorMarker(start: string, marker: string): string | null {
  let cur = resolve(start);
  while (true) {
    if (existsSync(join(cur, marker))) return cur;
    const parent = dirname(cur);
    if (parent === cur) return null;
    cur = parent;
  }
}

/** Resolves changed files for `--affected` via --files, env, git, or jj. */
export function resolveChangedFiles(
  root: string,
  explicitFiles: readonly string[],
  baseRef?: string,
): string[] {
  if (explicitFiles.length > 0) {
    return normalizeChangedFiles(root, explicitFiles);
  }
  const envRaw = process.env['IMP_CHANGED_FILES']?.trim();
  if (envRaw) {
    return normalizeChangedFiles(root, envRaw.split(/[,;\r\n]+/));
  }
  const gitRoot = findAncestorMarker(root, '.git');
  if (gitRoot) {
    const ref = baseRef?.trim() || 'HEAD';
    const diff = spawnSync('git', ['-C', root, 'diff', '--no-renames', '--name-only', ref, '--', '.'], {
      encoding: 'utf8',
    });
    if (diff.status !== 0) {
      throw new Error(`git diff against '${ref}' failed: ${diff.stderr.trim()}`);
    }
    const raw = diff.stdout.split(/\r?\n/).filter(Boolean);
    if (!baseRef || ref === 'HEAD') {
      const untracked = spawnSync(
        'git',
        ['-C', root, 'ls-files', '--full-name', '--others', '--exclude-standard', '--', '.'],
        {encoding: 'utf8'},
      );
      if (untracked.status === 0) {
        raw.push(...untracked.stdout.split(/\r?\n/).filter(Boolean));
      }
    }
    const prefix = toPosix(relative(gitRoot, root));
    const stripped = raw.map((p) => {
      const pos = toPosix(p);
      return prefix && pos.startsWith(`${prefix}/`) ? pos.slice(prefix.length + 1) : pos;
    });
    return normalizeChangedFiles(root, stripped);
  }
  const jjRoot = findAncestorMarker(root, '.jj');
  if (jjRoot) {
    const args = ['--no-pager', '--color=never', 'diff', '--name-only'];
    if (baseRef?.trim()) args.push('--from', baseRef.trim(), '--to', '@');
    args.push('--', '.');
    const res = spawnSync('jj', args, {cwd: root, encoding: 'utf8'});
    if (res.status !== 0) {
      const detail = res.stderr?.trim() || res.error?.message || `exit ${String(res.status)}`;
      throw new Error(`jj diff failed: ${detail}`);
    }
    const prefix = toPosix(relative(jjRoot, root));
    const raw = res.stdout
      .split(/\r?\n/)
      .map((ln) => toPosix(ln.trim()))
      .filter(Boolean)
      .map((p) => (prefix && p.startsWith(`${prefix}/`) ? p.slice(prefix.length + 1) : p));
    return normalizeChangedFiles(root, raw);
  }
  throw new Error(
    'Unable to determine changed files for --affected (pass --files <a,b>, set IMP_CHANGED_FILES, or run inside a git/jj checkout)',
  );
}

function writeJson(filePath: string, data: unknown): void {
  writeFileSync(filePath, JSON.stringify(data, null, 2) + '\n', 'utf8');
}

function formatSummaryLine(map: MapReport, report?: CoverageReport): string {
  const c = map.counts;
  const parts = [
    `scope=${map.scope}`,
    `views=${c.views}`,
    `modals=${c.modals}`,
    `endpoints=${c.endpoints}`,
    `actions=${c.actions}`,
    `total=${c.total}`,
  ];
  if (map.live) {
    parts.push(
      `live=${map.live.matched_live_elements}/${map.live.total_live_elements}`,
      `runtime_only=${map.live.runtime_only_count}`,
    );
  }
  if (report) {
    parts.push(
      `covered=${report.summary.overall.covered}/${report.summary.overall.total} (${report.summary.overall.pct.toFixed(1)}%)`,
      `holes=${report.holes.length}`,
    );
  }
  return parts.join(' | ');
}

function formatCliLine(r: CliReport): string {
  const run = r.items.filter((i) => i.status === 'run').length;
  return `cli run=${run}/${r.items.length} | commands=${r.commands_run} | probes=${r.probes} | findings=${r.findings.length}`;
}

/** Reads map_baseline.json: what each gate requires and which problems are accepted. */
function readBaseline(): ExploreBaseline & {readonly cli?: CliBaseline} {
  const path = join(HERE, 'map_baseline.json');
  if (!existsSync(path)) return {schema_version: 1, min_operated: {}, accepted: {}};
  return JSON.parse(readFileSync(path, 'utf8')) as ExploreBaseline & {cli?: CliBaseline};
}

/** Executes the map CLI and returns its process exit code. */
export async function runCli(argv: readonly string[]): Promise<number> {
  const opts = parseCliArgs(argv);
  if (opts.help) {
    process.stdout.write(USAGE);
    return 0;
  }

  const extracted = extractSurface({
    repoRoot: opts.root,
    ...(opts.scope !== undefined ? {scope: opts.scope} : {}),
    ...(opts.tscPath !== undefined ? {tscPath: opts.tscPath} : {}),
  });

  let map = extracted.map;
  let changedFiles: string[] | undefined;
  if (opts.affected) {
    changedFiles = resolveChangedFiles(extracted.effectiveRoot, opts.files, opts.affectedBase);
  }

  const needCoverage =
    opts.command === 'coverage' || opts.holes || opts.checklist || opts.failOnHoles;

  // Evaluate coverage before narrowing to --affected so changed test files also
  // surface their covered items and HTTP/RPC sibling disambiguation stays exact.
  let report: CoverageReport | undefined;
  if (needCoverage) {
    report = evaluateCoverage({
      root: extracted.effectiveRoot,
      map,
      inlineRustTests: extracted.inlineRustTests,
      isExternalScope: extracted.isExternalScope,
    });
  }

  if (changedFiles) {
    const affectedMap = filterAffectedMap(map, changedFiles, extracted.importsByFile);
    const affectedIds = new Set<string>([
      ...affectedMap.views.map((x) => x.id),
      ...affectedMap.modals.map((x) => x.id),
      ...affectedMap.endpoints.map((x) => x.id),
      ...affectedMap.actions.map((x) => x.id),
    ]);
    if (report) {
      const changedSet = new Set(changedFiles);
      const subset = report.items.filter(
        (it) =>
          affectedIds.has(it.id) ||
          it.test_files.some((tf) => changedSet.has(tf.replace(/#cfg\(test\)$/, ''))),
      );
      for (const it of subset) affectedIds.add(it.id);
      report = buildCoverageReportFromItems(
        map.scope,
        subset,
        report.test_files_scanned,
        report.inline_rust_test_files,
        changedFiles,
      );
      const views = map.views.filter((x) => affectedIds.has(x.id));
      const modals = map.modals.filter((x) => affectedIds.has(x.id));
      const endpoints = map.endpoints.filter((x) => affectedIds.has(x.id));
      const actions = map.actions.filter((x) => affectedIds.has(x.id));
      map = {
        ...map,
        counts: {
          views: views.length,
          modals: modals.length,
          endpoints: endpoints.length,
          actions: actions.length,
          total: views.length + modals.length + endpoints.length + actions.length,
        },
        views,
        modals,
        endpoints,
        actions,
      };
    } else {
      map = affectedMap;
    }
  }

  let screenshotGallery: string | undefined;
  let screenshotCount = 0;
  if (opts.live || opts.screenshots) {
    const cdpMod = await import('./map_cdp.ts');
    const cdpRes = await cdpMod.runCdpSurface({
      repoRoot: opts.root,
      map,
      ...(opts.liveMode ? {mode: opts.liveMode} : {}),
      ...(opts.impBin ? {impBin: opts.impBin} : {}),
      ...(opts.baseUrl ? {baseUrl: opts.baseUrl} : {}),
      ...(opts.filter ? {filter: opts.filter} : {}),
      viewports: cdpMod.parseViewports(opts.viewports),
      scheme: opts.scheme,
      doLive: opts.live,
      ...(opts.screenshots && opts.outDir ? {screenshotOutDir: opts.outDir} : {}),
      ...(opts.timeoutMs ? {timeoutMs: opts.timeoutMs} : {}),
    });
    map = cdpRes.map;
    if (cdpRes.screenshots) {
      screenshotGallery = cdpRes.screenshots.gallery;
      screenshotCount = cdpRes.screenshots.shots.length;
    }
  }

  let exploreLine: string | undefined;
  let checkFailures: string[] = [];
  if (opts.explore && opts.outDir) {
    const cdpMod = await import('./map_cdp.ts');
    const exploreMod = await import('./map_explore.ts');
    const ex = await exploreMod.runExplore({
      repoRoot: opts.root,
      map,
      outDir: opts.outDir,
      impBin: cdpMod.resolveImpBin(opts.root, opts.impBin),
      viewports: cdpMod.parseViewports(opts.viewports),
      scheme: opts.scheme,
      ...(opts.tscPath ? {tscPath: opts.tscPath} : {}),
      ...(opts.filter ? {filter: opts.filter} : {}),
      ...(opts.jobs ? {jobs: opts.jobs} : {}),
      ...(opts.maxDepth ? {maxDepth: opts.maxDepth} : {}),
      ...(opts.maxSteps ? {maxSteps: opts.maxSteps} : {}),
      ...(opts.timeoutMs ? {timeoutMs: opts.timeoutMs} : {}),
    });
    const n = (s: string): number => ex.items.filter((i) => i.status === s).length;
    const baselinePath = join(HERE, 'map_baseline.json');
    const baseline = readBaseline();
    if (opts.updateBaseline) {
      // Timing and machine speed move a few surfaces between runs.
      const min = Math.floor(n('exercised') * 0.95);
      const next = {...baseline, min_operated: {...baseline.min_operated, [ex.viewports.join(',')]: min}};
      writeFileSync(baselinePath, JSON.stringify(next, null, 2) + '\n');
    }
    if (opts.check) checkFailures = exploreMod.checkExplore(ex, baseline);
    exploreLine = `explore steps=${ex.steps} | operated=${n('exercised')} | seen=${n('seen')} | unreached=${n('unreached')} | unmapped=${ex.unmapped.length} | findings=${ex.findings.length}`;
  }

  // The binary lists its own commands, so the map cannot miss one.
  const cliBin = opts.impBin ?? process.env['IMP_MAP_BIN'];
  let cliMap: CliMap | undefined;
  let cliReport: CliReport | undefined;
  let cliBaseline: CliBaseline = {not_run: {}, accepted: {}};
  if (opts.cli || (cliBin && opts.scope === undefined && !opts.affected)) {
    const cliMod = await import('./map_cli.ts');
    const bin = opts.cli ? (await import('./map_cdp.ts')).resolveImpBin(opts.root, cliBin) : resolve(cliBin!);
    cliMap = cliMod.cliMap(cliMod.readCliTree(bin));
    if (opts.cli) {
      cliBaseline = {...cliBaseline, ...readBaseline().cli};
      cliReport = await cliMod.runCliMap({
        repoRoot: opts.root,
        impBin: bin,
        ...(opts.jobs ? {jobs: opts.jobs} : {}),
        ...(opts.filter ? {filter: opts.filter} : {}),
      });
      if (opts.check) checkFailures = [...checkFailures, ...cliMod.checkCli(cliReport, cliBaseline)];
    }
  }

  const checklist =
    opts.checklist && report
      ? buildChecklist(report, changedFiles ? 'affected' : 'holes')
      : undefined;

  if (opts.outDir) {
    mkdirSync(opts.outDir, {recursive: true});
    const written: string[] = [];
    const mapPath = join(opts.outDir, 'map.json');
    writeJson(mapPath, cliMap ? {...map, cli: cliMap} : map);
    written.push(mapPath);
    if (cliReport) {
      const jsonPath = join(opts.outDir, 'cli.json');
      const mdPath = join(opts.outDir, 'cli.md');
      writeJson(jsonPath, cliReport);
      writeFileSync(mdPath, (await import('./map_cli.ts')).formatCliMarkdown(cliReport, cliBaseline), 'utf8');
      written.push(jsonPath, mdPath);
    }
    if (report) {
      const covPath = join(opts.outDir, 'coverage.json');
      const holesPath = join(opts.outDir, 'coverage_holes.md');
      writeJson(covPath, report);
      writeFileSync(holesPath, formatCoverageHolesMarkdown(report, opts.maxHoles), 'utf8');
      written.push(covPath, holesPath);
    }
    if (checklist) {
      if (opts.format === 'json' || opts.format === 'both') {
        const p = join(opts.outDir, 'checklist.json');
        writeJson(p, checklist);
        written.push(p);
      }
      if (opts.format === 'md' || opts.format === 'both') {
        const p = join(opts.outDir, 'checklist.md');
        writeFileSync(p, formatChecklistMarkdown(checklist, opts.maxHoles), 'utf8');
        written.push(p);
      }
    }
    if (screenshotGallery) {
      written.push(screenshotGallery);
    }
    process.stdout.write(`${formatSummaryLine(map, report)}\n`);
    if (exploreLine) process.stdout.write(`${exploreLine}\n`);
    if (cliReport) process.stdout.write(`${formatCliLine(cliReport)}\n`);
    else if (cliMap) process.stdout.write(`cli commands=${cliMap.counts.commands} | items=${cliMap.counts.total}\n`);
    if (screenshotGallery) {
      process.stdout.write(`screenshots=${screenshotCount} | gallery=${screenshotGallery}\n`);
    }
    for (const w of written.sort(cmpStr)) {
      process.stdout.write(`wrote ${w}\n`);
    }
    if (opts.holes && report) {
      process.stdout.write('\n' + formatCoverageHolesMarkdown(report, Math.min(opts.maxHoles || 50, 50)));
    }
  } else if (cliReport) {
    if (opts.format === 'json') process.stdout.write(JSON.stringify(cliReport, null, 2) + '\n');
    else process.stdout.write(`${formatCliLine(cliReport)}\n`);
  } else if (checklist) {
    if (opts.format === 'json') {
      process.stdout.write(JSON.stringify(checklist, null, 2) + '\n');
    } else {
      process.stdout.write(formatChecklistMarkdown(checklist, opts.maxHoles));
    }
  } else if (report) {
    if (opts.format === 'json') {
      process.stdout.write(JSON.stringify(report, null, 2) + '\n');
    } else {
      process.stdout.write(formatCoverageHolesMarkdown(report, opts.maxHoles));
    }
  } else {
    process.stdout.write(JSON.stringify(cliMap ? {...map, cli: cliMap} : map, null, 2) + '\n');
  }

  if (checkFailures.length > 0) {
    process.stderr.write(`map: ${checkFailures.length} problem(s) against map_baseline.json\n`);
    for (const f of checkFailures) process.stderr.write(`  ${f}\n`);
    return 1;
  }
  if (opts.failOnHoles && report && report.holes.length > 0) {
    return 1;
  }
  return 0;
}

const isMain =
  process.argv[1] !== undefined &&
  import.meta.url === pathToFileURL(resolve(process.argv[1])).href;

if (isMain) {
  runCli(process.argv.slice(2))
    .then((code) => {
      process.exitCode = code;
    })
    .catch((err: unknown) => {
      const msg = err instanceof Error ? err.message : String(err);
      process.stderr.write(`map: ${msg}\n`);
      process.exitCode = 1;
    });
}
