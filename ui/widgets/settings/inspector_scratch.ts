/** Non-persisting `*scratch*` dry-run explorer for RPC MethodSpecs, tools, and Store commits. */

import {
  createBadge,
  createBanner,
  createCard,
  createField,
  createSkeleton,
  createStateCard,
  createTabs,
  createToolbar,
} from '@imp/components';

import {
  doorBadgeState,
  type DryRunApiResponse,
  formatPrettyJson,
  type InspectPayload,
  type ScratchApiResponse,
  type ScratchMode,
  synthesizeSchemaTemplate,
} from './inspector_types';
import {mkSettingsBtn} from './toml';
import type {SettingsHostAdapter} from './types';

const DEFAULT_COMMIT_OPS = formatPrettyJson([
  {
    PutNode: {
      id: 'scratch-demo-1',
      tags: ['note'],
      owner: 'human:owner',
      body: {title: 'Ephemeral *scratch* probe', status: 'draft'},
    },
  },
]);

const DEFAULT_COMMIT_READS = formatPrettyJson([{Node: {id: 'scratch-demo-1'}}]);

/** Controller API for the *scratch* dry-run explorer pane. */
export interface ScratchPaneController {
  mount: (container: HTMLElement) => void;
  syncCatalog: (payload: InspectPayload | null) => void;
  prefillRpc: (method: string, schema: Record<string, unknown> | null) => void;
  prefillTool: (name: string, schema: Record<string, unknown> | null) => void;
  setMode: (mode: ScratchMode) => void;
}

/** Creates the non-persisting `*scratch*` dry-run explorer controller for Settings > Inspector. */
export function createScratchPaneController(
  host: SettingsHostAdapter,
): ScratchPaneController {
  let mode: ScratchMode = 'rpc';
  let catalog: InspectPayload | null = null;
  let running = false;

  let rpcMethod = 'store/read';
  let rpcParams = formatPrettyJson({handle: 1, read: 'HeadSeq'});
  let rpcSimRead = true;

  let toolName = 'spawn';
  let toolArgs = formatPrettyJson({instructions: 'Summarize active tasks'});

  let commitPre = '[]';
  let commitOps = DEFAULT_COMMIT_OPS;
  let commitReads = DEFAULT_COMMIT_READS;
  let commitEmpty = false;

  let lastOutput: {
    ok: boolean;
    headline: string;
    proof: string;
    errors: string[];
    detail: unknown;
    schema?: unknown;
  } | null = null;

  let refs: {
    modeTabs: ImpTabsElement;
    rpcForm: HTMLElement;
    rpcSelect: HTMLSelectElement;
    rpcTextarea: HTMLTextAreaElement;
    rpcSimChk: HTMLInputElement;
    toolForm: HTMLElement;
    toolSelect: HTMLSelectElement;
    toolTextarea: HTMLTextAreaElement;
    commitForm: HTMLElement;
    commitPreTa: HTMLTextAreaElement;
    commitOpsTa: HTMLTextAreaElement;
    commitReadsTa: HTMLTextAreaElement;
    commitEmptyChk: HTMLInputElement;
    resultHost: HTMLElement;
  } | null = null;

  function syncOptions(
    sel: HTMLSelectElement,
    items: ReadonlyArray<{value: string; label: string}>,
    current: string,
  ): string {
    const prev = current || items[0]?.value || '';
    sel.replaceChildren();
    for (const item of items) {
      const opt = document.createElement('option');
      opt.value = item.value;
      opt.textContent = item.label;
      if (item.value === prev) opt.selected = true;
      sel.appendChild(opt);
    }
    if (prev && !items.some((i) => i.value === prev)) {
      const custom = document.createElement('option');
      custom.value = prev;
      custom.textContent = prev;
      custom.selected = true;
      sel.prepend(custom);
    }
    return sel.value || prev;
  }

  function renderResult(): void {
    if (!refs) return;
    const out = refs.resultHost;
    out.replaceChildren();
    if (running) {
      const loadingCard = createStateCard({
        state: 'loading',
        title: 'Evaluating in isolated *scratch*…',
      });
      loadingCard.dataset.scratchStatus = 'running';
      out.append(createSkeleton({variant: 'kv', lines: 3}), loadingCard);
      return;
    }
    if (!lastOutput) {
      const idleCard = createStateCard({
        state: 'empty',
        title: 'Ready for *scratch* dry-run',
        message:
          'Stage an RPC payload, tool argument object, or Store commit above to validate schemas, capabilities, and CAS diffs without mutating live state.',
      });
      idleCard.dataset.scratchStatus = 'idle';
      out.appendChild(idleCard);
      return;
    }
    const verdict = createBadge(lastOutput.ok ? 'Valid' : 'Rejected', {
      variant: 'state',
      state: lastOutput.ok ? 'ok' : 'bad',
    });
    verdict.dataset.scratchVerdict = lastOutput.ok ? 'valid' : 'rejected';
    const proof = createBadge(lastOutput.proof, {variant: 'pill'});

    const bodyNodes: HTMLElement[] = [];
    if (lastOutput.errors.length > 0) {
      const errBanner = createBanner({
        tone: 'bad',
        message: lastOutput.errors.join(' · '),
      });
      errBanner.dataset.scratchErrors = '1';
      bodyNodes.push(errBanner);
    }
    bodyNodes.push(
      host.el(
        'pre',
        {class: 'w-insp-pre', 'data-scratch-json': '1'},
        formatPrettyJson(lastOutput.detail),
      ),
    );
    if (lastOutput.schema !== undefined && lastOutput.schema !== null) {
      const details = host.el('details', {class: 'w-insp-details'});
      details.append(
        host.el('summary', {}, 'Contract JSON Schema'),
        host.el(
          'pre',
          {class: 'w-insp-pre'},
          formatPrettyJson(lastOutput.schema),
        ),
      );
      bodyNodes.push(details);
    }
    const card = createCard({
      elevation: 'low',
      className: 'w-insp-result-card',
      title: lastOutput.headline,
      actions: [verdict, proof],
      body: bodyNodes,
    });
    card.dataset.scratchResult = lastOutput.ok ? 'ok' : 'err';
    out.appendChild(card);
  }

  function syncVisibility(): void {
    if (!refs) return;
    refs.modeTabs.setActive(mode);
    refs.rpcForm.hidden = mode !== 'rpc';
    refs.toolForm.hidden = mode !== 'tool';
    refs.commitForm.hidden = mode !== 'commit';
    if (refs.rpcTextarea.value !== rpcParams) {
      refs.rpcTextarea.value = rpcParams;
    }
    refs.rpcSimChk.checked = rpcSimRead;
    if (refs.toolTextarea.value !== toolArgs) {
      refs.toolTextarea.value = toolArgs;
    }
    if (refs.commitPreTa.value !== commitPre) {
      refs.commitPreTa.value = commitPre;
    }
    if (refs.commitOpsTa.value !== commitOps) {
      refs.commitOpsTa.value = commitOps;
    }
    if (refs.commitReadsTa.value !== commitReads) {
      refs.commitReadsTa.value = commitReads;
    }
    refs.commitEmptyChk.checked = commitEmpty;

    if (catalog) {
      rpcMethod = syncOptions(
        refs.rpcSelect,
        catalog.methods.map((m) => ({
          value: m.method,
          label: `${m.method} (${m.mode} · ${m.category})`,
        })),
        rpcMethod,
      );
      toolName = syncOptions(
        refs.toolSelect,
        catalog.tools.map((t) => ({
          value: t.name,
          label: `${t.name} [${t.door} · ${t.source}]`,
        })),
        toolName,
      );
    }
    renderResult();
  }

  function parseJsonInput(
    raw: string,
    label: string,
  ): {ok: true; value: unknown} | {ok: false; err: string} {
    const trimmed = raw.trim();
    if (!trimmed) {
      return {
        ok: true,
        value: label === 'params' || label === 'args' ? {} : [],
      };
    }
    try {
      return {ok: true, value: JSON.parse(trimmed)};
    } catch (exc) {
      return {
        ok: false,
        err: `Invalid ${label} JSON: ${exc instanceof Error ? exc.message : String(exc)}`,
      };
    }
  }

  async function runRpcDryRun(): Promise<void> {
    const parsed = parseJsonInput(rpcParams, 'params');
    if (!parsed.ok) {
      lastOutput = {
        ok: false,
        headline: `rpc ${rpcMethod}`,
        proof: 'dry_run · persisted=false',
        errors: [parsed.err],
        detail: {method: rpcMethod},
      };
      renderResult();
      return;
    }
    running = true;
    renderResult();
    const res = await host.api<DryRunApiResponse>('/api/inspect/dry-run', {
      body: {
        kind: 'rpc',
        method: rpcMethod,
        params: parsed.value,
        simulate_read: rpcSimRead && rpcMethod === 'store/read',
      },
    });
    running = false;
    const rep = res.data?.report;
    lastOutput = {
      ok: Boolean(res.ok && rep?.valid),
      headline: `rpc ${rep?.method || rpcMethod}`,
      proof: 'dry_run · persisted=false',
      errors:
        rep?.errors ||
        (res.data?.error
          ? [res.data.error]
          : res.ok
            ? []
            : ['RPC dry-run request failed']),
      detail: {
        mode: rep?.mode,
        category: rep?.category,
        providers: rep?.providers,
        request: rep?.request,
        ...(rep?.simulated_result !== undefined &&
        rep?.simulated_result !== null
          ? {simulated_result: rep.simulated_result}
          : {}),
      },
      schema: rep?.input_schema,
    };
    renderResult();
  }

  async function runToolDryRun(): Promise<void> {
    const parsed = parseJsonInput(toolArgs, 'args');
    if (!parsed.ok) {
      lastOutput = {
        ok: false,
        headline: `tool ${toolName}`,
        proof: 'dry_run · never executed',
        errors: [parsed.err],
        detail: {tool: toolName},
      };
      renderResult();
      return;
    }
    running = true;
    renderResult();
    const res = await host.api<DryRunApiResponse>('/api/inspect/dry-run', {
      body: {kind: 'tool', name: toolName, args: parsed.value},
    });
    running = false;
    const rep = res.data?.report;
    const door = rep?.door || 'two_way';
    lastOutput = {
      ok: Boolean(res.ok && rep?.valid),
      headline: `tool ${rep?.tool || toolName} [${door}]`,
      proof: `dry_run · state=${doorBadgeState(door)} · persisted=false`,
      errors:
        rep?.errors ||
        (res.data?.error
          ? [res.data.error]
          : res.ok
            ? []
            : ['Tool dry-run request failed']),
      detail: {
        source: rep?.source,
        door: rep?.door,
        enabled: rep?.enabled,
        permitted: rep?.permitted,
        timeout_ms: rep?.timeout_ms ?? null,
        args: rep?.args,
      },
      schema: rep?.parameters,
    };
    renderResult();
  }

  async function runCommitScratch(): Promise<void> {
    const pPre = parseJsonInput(commitPre, 'preconditions');
    const pOps = parseJsonInput(commitOps, 'ops');
    const pReads = parseJsonInput(commitReads, 'reads');
    const parseErrs = [pPre, pOps, pReads].flatMap((p) =>
      p.ok ? [] : [p.err],
    );
    if (parseErrs.length > 0) {
      lastOutput = {
        ok: false,
        headline: '*scratch* commit',
        proof: 'rolled_back=true · live store untouched',
        errors: parseErrs,
        detail: {},
      };
      renderResult();
      return;
    }
    running = true;
    renderResult();
    const res = await host.api<ScratchApiResponse & {error?: string}>(
      '/api/inspect/scratch',
      {
        body: {
          preconditions: pPre.ok ? pPre.value : [],
          ops: pOps.ok ? pOps.value : [],
          reads: pReads.ok ? pReads.value : [],
          empty: commitEmpty,
        },
      },
    );
    running = false;
    const d = res.data;
    if (!res.ok || !d || !d.fork) {
      lastOutput = {
        ok: false,
        headline: '*scratch* commit',
        proof: 'rolled_back=true · live store untouched',
        errors: [d?.error || 'Scratch simulation failed'],
        detail: d || {},
      };
      renderResult();
      return;
    }
    const changeCount =
      d.diff.nodes_created.length +
      d.diff.nodes_updated.length +
      d.diff.nodes_deleted.length +
      d.diff.edges_added.length +
      d.diff.edges_removed.length +
      d.diff.table_rows_upserted.length +
      d.diff.table_rows_deleted.length;
    lastOutput = {
      ok: d.ok,
      headline: `*scratch* commit (${changeCount} diff${changeCount === 1 ? '' : 's'}, ${d.events.length} event${d.events.length === 1 ? '' : 's'})`,
      proof: `rolled_back=${d.rolled_back} · live head_seq=${d.fork.source_head_seq} unchanged`,
      errors: d.error
        ? [`${d.error_kind ? `[${d.error_kind}] ` : ''}${d.error}`]
        : [],
      detail: {
        fork: d.fork,
        diff: d.diff,
        events: d.events,
        ...(d.reads && d.reads.length > 0 ? {reads: d.reads} : {}),
      },
    };
    renderResult();
  }

  return {
    mount(container: HTMLElement): void {
      if (refs) {
        syncVisibility();
        return;
      }
      const wrap = host.el('div', {
        class: 'w-insp-scratch',
        'data-inspector-scratch': '1',
      });
      const banner = createBanner({
        tone: 'ok',
        message:
          'Ephemeral · 0 live writes — validate JSON-RPC MethodSpecs, tool arguments, and rolled-back Store commits against a forked in-memory snapshot.',
      });

      const modeTabs = createTabs({
        items: [
          {id: 'rpc', label: 'RPC Dry-Run'},
          {id: 'tool', label: 'Tool Dry-Run'},
          {id: 'commit', label: 'Store Commit'},
        ],
        activeId: mode,
        ariaLabel: '*scratch* evaluation mode',
        onSelect: (id: string) => {
          mode = id as ScratchMode;
          lastOutput = null;
          syncVisibility();
        },
      });
      modeTabs
        .querySelectorAll<HTMLButtonElement>('[role="tab"][data-tab-id]')
        .forEach((btn) => {
          btn.setAttribute('data-scratch-mode', btn.dataset.tabId || '');
        });

      const mkCodeField = (
        label: string,
        rows: number,
        dataKey: string,
        ariaLabel: string,
        onInput: (val: string) => void,
      ): {field: ImpFieldElement; ta: HTMLTextAreaElement} => {
        const field = createField({label, type: 'textarea', rows, onInput});
        field.classList.add('w-insp-code-field');
        const ta = field.controlEl as HTMLTextAreaElement;
        ta.spellcheck = false;
        ta.setAttribute(dataKey, '1');
        ta.setAttribute('aria-label', ariaLabel);
        return {field, ta};
      };

      // RPC form
      const rpcForm = host.el('div', {
        class: 'w-insp-form',
        'data-scratch-form': 'rpc',
      });
      const rpcSelectField = createField({
        label: 'MethodSpec',
        type: 'select',
        options: [],
        onChange: (val) => {
          rpcMethod = val;
        },
      });
      const rpcSelect = rpcSelectField.controlEl as HTMLSelectElement;
      rpcSelect.dataset.scratchRpcMethod = '1';
      rpcSelect.setAttribute('aria-label', 'JSON-RPC method');

      const {field: rpcParamsField, ta: rpcTextarea} = mkCodeField(
        'Params (JSON)',
        5,
        'data-scratch-rpc-params',
        'JSON-RPC params JSON',
        (val) => {
          rpcParams = val;
        },
      );
      const rpcSimField = createField({
        label: 'Evaluate store/read on forked snapshot',
        type: 'checkbox',
        checked: rpcSimRead,
        onChange: () => {
          rpcSimRead = rpcSimChk.checked;
        },
      });
      const rpcSimChk = rpcSimField.controlEl as HTMLInputElement;
      rpcSimChk.dataset.scratchRpcSim = '1';

      const rpcActions = createToolbar(
        [
          mkSettingsBtn(
            host,
            'Fill schema template',
            {'data-action': 'scratch-rpc-template'},
            () => {
              const spec = catalog?.methods.find((m) => m.method === rpcMethod);
              rpcParams = formatPrettyJson(
                synthesizeSchemaTemplate(spec?.input_schema),
              );
              rpcTextarea.value = rpcParams;
            },
          ),
          rpcSimField,
        ],
        [
          mkSettingsBtn(
            host,
            'Validate RPC',
            {class: 'active', 'data-action': 'scratch-rpc-run'},
            () => {
              void runRpcDryRun();
            },
          ),
        ],
        {ariaLabel: 'RPC dry-run actions'},
      );
      rpcForm.append(rpcSelectField, rpcParamsField, rpcActions);

      // Tool form
      const toolForm = host.el('div', {
        class: 'w-insp-form',
        'data-scratch-form': 'tool',
        hidden: 'hidden',
      });
      const toolSelectField = createField({
        label: 'Registered Tool',
        type: 'select',
        options: [],
        onChange: (val) => {
          toolName = val;
        },
      });
      const toolSelect = toolSelectField.controlEl as HTMLSelectElement;
      toolSelect.dataset.scratchToolName = '1';
      toolSelect.setAttribute('aria-label', 'Tool name');

      const {field: toolArgsField, ta: toolTextarea} = mkCodeField(
        'Arguments (JSON object)',
        5,
        'data-scratch-tool-args',
        'Tool arguments JSON',
        (val) => {
          toolArgs = val;
        },
      );
      const toolActions = createToolbar(
        [
          mkSettingsBtn(
            host,
            'Fill schema template',
            {'data-action': 'scratch-tool-template'},
            () => {
              const spec = catalog?.tools.find((t) => t.name === toolName);
              toolArgs = formatPrettyJson(
                synthesizeSchemaTemplate(spec?.parameters),
              );
              toolTextarea.value = toolArgs;
            },
          ),
        ],
        [
          mkSettingsBtn(
            host,
            'Validate Tool',
            {class: 'active', 'data-action': 'scratch-tool-run'},
            () => {
              void runToolDryRun();
            },
          ),
        ],
        {ariaLabel: 'Tool dry-run actions'},
      );
      toolForm.append(toolSelectField, toolArgsField, toolActions);

      // Store commit form
      const commitForm = host.el('div', {
        class: 'w-insp-form',
        'data-scratch-form': 'commit',
        hidden: 'hidden',
      });
      const {field: commitPreField, ta: commitPreTa} = mkCodeField(
        'Preconditions (CAS guards JSON array)',
        2,
        'data-scratch-commit-pre',
        'Commit preconditions JSON',
        (val) => {
          commitPre = val;
        },
      );
      const {field: commitOpsField, ta: commitOpsTa} = mkCodeField(
        'Operations (CommitOp JSON array)',
        6,
        'data-scratch-commit-ops',
        'Commit operations JSON',
        (val) => {
          commitOps = val;
        },
      );
      const {field: commitReadsField, ta: commitReadsTa} = mkCodeField(
        'Post-commit reads (optional StoreRead JSON array)',
        2,
        'data-scratch-commit-reads',
        'Follow-up StoreRead queries JSON',
        (val) => {
          commitReads = val;
        },
      );
      const commitEmptyField = createField({
        label: 'Start from empty snapshot',
        type: 'checkbox',
        checked: commitEmpty,
        onChange: () => {
          commitEmpty = commitEmptyChk.checked;
        },
      });
      const commitEmptyChk = commitEmptyField.controlEl as HTMLInputElement;
      commitEmptyChk.dataset.scratchCommitEmpty = '1';

      const commitActions = createToolbar(
        [
          mkSettingsBtn(
            host,
            'Reset example',
            {'data-action': 'scratch-commit-reset'},
            () => {
              commitPre = '[]';
              commitOps = DEFAULT_COMMIT_OPS;
              commitReads = DEFAULT_COMMIT_READS;
              syncVisibility();
            },
          ),
          commitEmptyField,
        ],
        [
          mkSettingsBtn(
            host,
            'Simulate Commit',
            {class: 'active', 'data-action': 'scratch-commit-run'},
            () => {
              void runCommitScratch();
            },
          ),
        ],
        {ariaLabel: 'Store commit simulation actions'},
      );
      commitForm.append(
        commitPreField,
        commitOpsField,
        commitReadsField,
        commitActions,
      );

      const resultHost = host.el('div', {
        class: 'w-insp-result-host',
        'data-scratch-output': '1',
      });
      wrap.append(banner, modeTabs, rpcForm, toolForm, commitForm, resultHost);
      container.appendChild(wrap);
      refs = {
        modeTabs,
        rpcForm,
        rpcSelect,
        rpcTextarea,
        rpcSimChk,
        toolForm,
        toolSelect,
        toolTextarea,
        commitForm,
        commitPreTa,
        commitOpsTa,
        commitReadsTa,
        commitEmptyChk,
        resultHost,
      };
      syncVisibility();
    },
    syncCatalog(payload: InspectPayload | null): void {
      catalog = payload;
      syncVisibility();
    },
    prefillRpc(method: string, schema: Record<string, unknown> | null): void {
      mode = 'rpc';
      rpcMethod = method;
      rpcParams =
        method === 'store/read'
          ? formatPrettyJson({handle: 1, read: 'HeadSeq'})
          : formatPrettyJson(synthesizeSchemaTemplate(schema));
      lastOutput = null;
      syncVisibility();
    },
    prefillTool(name: string, schema: Record<string, unknown> | null): void {
      mode = 'tool';
      toolName = name;
      toolArgs = formatPrettyJson(synthesizeSchemaTemplate(schema));
      lastOutput = null;
      syncVisibility();
    },
    setMode(next: ScratchMode): void {
      mode = next;
      syncVisibility();
    },
  };
}
