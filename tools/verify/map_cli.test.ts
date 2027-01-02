/** Unit tests for the command-line map: argument matching, scenarios, and the gate. */

import assert from 'node:assert/strict';
import {chmodSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {describe, it} from 'node:test';

import {checkCli, cliItems, type CliReport, type CliTree, formatCliMarkdown, resolveArgv, runCliMap, type TreeArg} from './map_cli.ts';
import {parseCliArgs} from './map.ts';

const arg = (id: string, over: Partial<TreeArg> = {}): TreeArg => ({
  id,
  long: id,
  short: null,
  aliases: [],
  positional: false,
  required: false,
  global: false,
  hidden: false,
  takes_value: false,
  value_optional: false,
  require_equals: false,
  multiple: false,
  last: false,
  values: [],
  help: `The ${id}.`,
  ...over,
});

const TREE: CliTree = {
  schema: 'imp.inspect.cli@v1',
  version: '1.0.0',
  commands: [
    {path: 'imp', about: 'Root.', aliases: [], hidden: false, needs_subcommand: false, args: [arg('json', {global: true}), arg('state', {global: true, takes_value: true})]},
    {path: 'imp pkg', about: 'Packages.', aliases: ['plugin'], hidden: false, needs_subcommand: true, args: []},
    {
      path: 'imp pkg add',
      about: 'Add one.',
      aliases: [],
      hidden: false,
      needs_subcommand: false,
      args: [
        arg('name', {long: null, positional: true, takes_value: true, required: true}),
        arg('yes', {short: 'y'}),
        arg('mode', {takes_value: true, values: ['fast', 'slow'], aliases: ['how']}),
      ],
    },
  ],
};

const ids = (argv: readonly string[]): readonly string[] => [...resolveArgv(TREE, argv).items].sort();

describe('map --cli', () => {
  it('matches arguments to the command, option, argument, and value they use', () => {
    assert.deepEqual(ids(['plugin', 'add', 'x', '-y', '--how=slow', '--state', 'db', '--json']), [
      'imp',
      'imp --json',
      'imp --state',
      'imp pkg',
      'imp pkg add',
      'imp pkg add --mode',
      'imp pkg add --mode=slow',
      'imp pkg add --yes',
      'imp pkg add <name>',
    ]);
    assert.match(resolveArgv(TREE, ['pkg', 'add', '--nope']).error ?? '', /--nope/);
    assert.equal(resolveArgv(TREE, ['help', 'pkg']).error, undefined);
  });

  it('fails on anything not run, on findings, and on stale or unexplained exceptions', () => {
    const report: CliReport = {
      schema_version: 1,
      version: '1.0.0',
      items: cliItems(TREE).map((i) => (i.id === 'imp pkg add --yes' ? {...i, status: 'not_run', scenarios: []} : {...i, status: 'run', scenarios: ['s']})),
      findings: [{key: 'crash|x', kind: 'crash', where: 'x', detail: 'boom', argv: []}],
      scenarios: 1,
      commands_run: 1,
      probes: 0,
    };
    assert.deepEqual(checkCli(report).map((l) => l.split(' (')[0]), ['never run: imp pkg add --yes', 'crash: x: boom']);
    assert.deepEqual(checkCli(report, {not_run: {'imp pkg add --yes': 'Why.'}, accepted: {'crash|x': 'Why.'}}), []);
    const stale = checkCli(report, {not_run: {'imp pkg add --yes': ' ', 'imp gone': 'Why.', 'imp pkg': 'Why.'}, accepted: {'crash|x': 'Why.', 'crash|y': 'Why.'}}).join('\n');
    for (const want of [/no such item/, /it was run/, /needs a reason for 'imp pkg add --yes'/, /no longer happens/]) assert.match(stale, want);
    assert.match(formatCliMarkdown(report), /✗ `--yes`/);
  });

  it('counts an option only when the command gave the expected result', async () => {
    const dir = mkdtempSync(join(tmpdir(), 'map-cli-test-'));
    try {
      const bin = join(dir, 'imp');
      const tree = JSON.stringify(TREE).replaceAll("'", '');
      writeFileSync(bin, `#!/bin/sh\ncase "$*" in\n  "inspect cli --json") echo '${tree}' ;;\n  *fast*) echo fine ;;\n  *) echo broken; exit 3 ;;\nesac\n`);
      chmodSync(bin, 0o755);
      const report = await runCliMap({
        repoRoot: dir,
        impBin: bin,
        filter: 'demo',
        scenarios: [
          {
            name: 'demo',
            run: async (b) => {
              await b.run(['pkg', 'add', 'x', '--mode', 'fast'], {out: /fine/});
              await b.run(['pkg', 'add', 'x', '--mode', 'slow', '-y']);
              await b.run(['pkg', 'add', 'x', '--mode', 'fast', '--json'], {json: (v) => v.ok});
            },
          },
        ],
      });
      const run = report.items.filter((i) => i.status === 'run').map((i) => i.id);
      assert.ok(run.includes('imp pkg add --mode=fast'));
      for (const id of ['imp pkg add --mode=slow', 'imp pkg add --yes', 'imp --json']) assert.ok(!run.includes(id), id);
      assert.ok(report.findings.some((f) => f.kind === 'wrong_result' && f.detail.includes('exit 3, expected 0')));
    } finally {
      rmSync(dir, {recursive: true, force: true});
    }
  });

  it('checks only the command line unless --explore is given', () => {
    assert.equal(parseCliArgs(['--cli', '--check']).explore, false);
    assert.equal(parseCliArgs(['--check', '--out', '/x']).explore, true);
    assert.equal(parseCliArgs(['--cli', '--explore', '--check', '--out', '/x']).explore, true);
  });
});
