import {
  createBadge,
  createBanner,
  createButton,
  createSection,
  createStateCard,
} from '@imp/components';
import {propose, TwoWay} from '@imp/doors';
import {eventTopicMatchesPattern, shortKindBadge} from './layout';
import type {GroupToggleOptions, PluginGraphHostAdapter} from './types';

function pluginBadgeState(status: string): string {
  if (status === 'running' || status === 'active') return 'ok';
  if (status === 'starting' || status === 'stopping') return 'working';
  if (status === 'error' || status === 'denied') return 'bad';
  return 'idle';
}

function renderChipGroup(
  host: PluginGraphHostAdapter,
  title: string,
  items: Array<{ id: string; label: string; isImpact?: boolean; isDenied?: boolean }>,
  onSelect: (id: string) => void,
): HTMLElement | null {
  if (!items.length) return null;
  const wrap = host.el('div', { class: 'pg-chip-list' });
  for (const it of items) {
    const cls = `pg-chip${it.isImpact ? ' is-impact' : ''}${it.isDenied ? ' is-denied' : ''}`;
    const btn = createButton({
      label: it.label,
      variant: 'outlined',
      size: 'sm',
      className: cls,
      onClick: () => onSelect(it.id),
    });
    btn.querySelector('button')?.setAttribute('data-inspect-jump', it.id);
    wrap.appendChild(btn);
  }
  return createSection({ title, count: items.length, collapsible: false, content: wrap });
}

function renderGroupImpactBox(
  host: PluginGraphHostAdapter,
  groupName: string,
  impact: PluginGroupToggleImpact | null | undefined,
): HTMLElement | null {
  if (!impact) return null;
  const warnings = [
    ...impact.blocking_requires,
    ...impact.unowned_tables,
    ...impact.duplicate_owners,
    ...impact.dangling_on,
    ...impact.orphan_emits,
    ...impact.incomplete_state_pairs,
  ];
  const ds = impact.dropped_surfaces || {};
  const hasDropped = Boolean(
    ds.tools?.length ||
      ds.owned_tables?.length ||
      ds.emitted_events?.length ||
      ds.emit_schemes?.length ||
      ds.downstream_plugins?.length,
  );
  if (!warnings.length && !hasDropped && (impact.connected_group?.length || 0) <= 1) return null;
  const box = host.el('div', { class: 'pg-impact-box', 'data-group-impact': groupName });
  box.appendChild(
    host.el(
      'div',
      { class: 'imp-section-title' },
      impact.enabled ? 'Enable Preflight Impact' : 'Atomic Group Disable Impact',
    ),
  );
  for (const f of warnings) {
    box.appendChild(
      createBanner({
        tone: f.severity === 'error' ? 'bad' : 'warn',
        message: f.message,
      }),
    );
  }
  if ((impact.connected_group?.length || 0) > 1) {
    box.appendChild(
      host.el(
        'div',
        { class: 'w-muted', 'data-co-toggle-group': impact.connected_group.join(',') },
        `Coupled group: ${impact.connected_group.join(', ')}`,
      ),
    );
  }
  return box;
}

function renderGroupToggleControls(
  host: PluginGraphHostAdapter,
  gd: PluginGroupDetail,
  pending: Set<string>,
  onToggleGroup?: (group: string, enabled: boolean, opts?: GroupToggleOptions) => void,
): HTMLElement | null {
  if (!onToggleGroup) return null;
  const busy = pending.has(`group:${gd.name}`) || pending.has(gd.name);
  const nextEnabled = !gd.enabled;
  const impact = gd.disable_impact;
  const hasBlocking = Boolean(
    impact &&
      (impact.blocking_requires.length ||
        impact.unowned_tables.length ||
        impact.duplicate_owners.length),
  );
  const row = host.el('div', { class: 'w-card-actions' });
  const toggleDoor = TwoWay<void, void>({
    id: 'plugin_graph.toggle_group',
    label: `${nextEnabled ? 'Enable' : 'Disable'} group ${gd.name} (${gd.scope})`,
    capabilities: ['store.write'],
    run: () => onToggleGroup(gd.name, nextEnabled, { scope: gd.scope }),
  });
  const btn = createButton({
    label: gd.pinned
      ? 'Pinned'
      : gd.enabled
        ? 'Disable Group'
        : 'Enable Group',
    variant: gd.enabled ? 'outlined' : 'filled',
    size: 'sm',
    disabled: busy || gd.pinned,
    title: gd.pinned
      ? `Pinned safety group '${gd.name}' (${gd.scope}) cannot be disabled`
      : hasBlocking
        ? `Disabling '${gd.name}' (${gd.scope}) triggers contract impact confirmation`
        : `Atomically toggle '${gd.name}' in ${gd.scope} scope`,
    onClick: () => {
      if (!gd.pinned) void propose(toggleDoor, undefined);
    },
  });
  const inner = btn.querySelector('button');
  inner?.setAttribute('data-inspector-action', 'toggle-group');
  inner?.setAttribute('data-toggle-group', gd.name);
  inner?.setAttribute('data-toggle-scope', gd.scope);
  row.appendChild(btn);

  if (impact && (impact.connected_group?.length || 0) > 1 && !gd.pinned) {
    const coDoor = TwoWay<void, void>({
      id: 'plugin_graph.co_toggle_group',
      label: `${nextEnabled ? 'Enable' : 'Disable'} coupled group (${impact.connected_group.join(', ')})`,
      capabilities: ['store.write'],
      run: () => onToggleGroup(gd.name, nextEnabled, { scope: gd.scope, coToggle: true }),
    });
    const coBtn = createButton({
      label: `${nextEnabled ? 'Enable' : 'Disable'} Coupled (${impact.connected_group.length})`,
      variant: 'outlined',
      size: 'sm',
      disabled: busy,
      title: `Atomically toggle ${impact.connected_group.join(', ')} together with zero dangling rules`,
      onClick: () => {
        void propose(coDoor, undefined);
      },
    });
    coBtn.querySelector('button')?.setAttribute('data-inspector-action', 'co-toggle-group');
    row.appendChild(coBtn);
  }
  return row;
}

function renderGroupConfigEditor(
  host: PluginGraphHostAdapter,
  gd: PluginGroupDetail,
  pending: Set<string>,
  onSave?: (group: string, scope: string, patch: Record<string, unknown>) => void,
): HTMLElement | null {
  if (!onSave || !gd.config_schema) return null;
  const rawProps = gd.config_schema.properties;
  if (!rawProps || typeof rawProps !== 'object') return null;
  const entries = Object.entries(rawProps as Record<string, Record<string, unknown>>).filter(
    ([k, spec]) => k !== 'enabled' && Boolean(spec && typeof spec === 'object'),
  );
  if (!entries.length) return null;
  const current = gd.config || {};
  const busy = pending.has(`group:${gd.name}`) || pending.has(gd.name);
  const wrap = host.el('div', {
    style: 'display:flex;flex-direction:column;gap:6px;',
    'data-group-config-editor': gd.name,
  });
  const errEl = host.el('div', { class: 'w-muted', hidden: 'hidden', 'data-group-config-error': '1' });
  const readers: Array<() => [string, unknown]> = [];

  for (const [key, spec] of entries) {
    const rawType = Array.isArray(spec.type)
      ? String(spec.type.find((t) => t !== 'null') || 'string')
      : String(spec.type || 'string');
    const enumVals = Array.isArray(spec.enum) ? spec.enum : null;
    const initVal = current[key] !== undefined ? current[key] : spec.default;
    const desc = typeof spec.description === 'string' ? spec.description : '';
    const fieldRow = host.el('label', {
      style: 'display:flex;flex-direction:column;gap:2px;font-size:11.5px;',
      title: desc,
    });
    fieldRow.appendChild(
      host.el(
        'span',
        { style: 'font-family:ui-monospace,monospace;font-weight:600;' },
        `${key} (${rawType})`,
      ),
    );
    if (enumVals && enumVals.length) {
      const sel = host.el('select', {
        class: 'pg-kind-select',
        'data-group-config-field': key,
      }) as HTMLSelectElement;
      const emptyOpt = host.el('option', { value: '' }, '— default —') as HTMLOptionElement;
      sel.appendChild(emptyOpt);
      enumVals.forEach((ev, idx) => {
        const sv = String(ev);
        const opt = host.el('option', { value: String(idx) }, sv) as HTMLOptionElement;
        if (initVal !== undefined && Object.is(initVal, ev)) opt.selected = true;
        sel.appendChild(opt);
      });
      fieldRow.appendChild(sel);
      readers.push(() => {
        if (sel.value === '') return [key, null];
        const idx = Number(sel.value);
        return [key, Number.isInteger(idx) && idx >= 0 && idx < enumVals.length ? enumVals[idx] : null];
      });
    } else if (rawType === 'boolean') {
      const cb = host.el('input', {
        type: 'checkbox',
        'data-group-config-field': key,
      }) as HTMLInputElement;
      cb.checked = Boolean(initVal);
      fieldRow.style.flexDirection = 'row';
      fieldRow.style.alignItems = 'center';
      fieldRow.style.justifyContent = 'space-between';
      fieldRow.appendChild(cb);
      readers.push(() => [key, cb.checked]);
    } else if (rawType === 'integer' || rawType === 'number') {
      const inp = host.el('input', {
        type: 'number',
        class: 'pg-search',
        style: 'min-width:0;width:100%;',
        'data-group-config-field': key,
        ...(rawType === 'integer' ? { step: '1' } : {}),
      }) as HTMLInputElement;
      if (typeof initVal === 'number') inp.value = String(initVal);
      fieldRow.appendChild(inp);
      readers.push(() => {
        const raw = inp.value.trim();
        if (!raw) return [key, null];
        const parsed = Number(raw);
        if (!Number.isFinite(parsed) || (rawType === 'integer' && !Number.isInteger(parsed))) {
          throw new Error(`'${key}' must be a valid ${rawType}`);
        }
        return [key, parsed];
      });
    } else if (rawType === 'array' || rawType === 'object') {
      const inp = host.el('input', {
        type: 'text',
        class: 'pg-search',
        style: 'min-width:0;width:100%;font-family:ui-monospace,monospace;',
        placeholder: rawType === 'array' ? '["..."]' : '{...}',
        'data-group-config-field': key,
      }) as HTMLInputElement;
      if (initVal !== undefined) inp.value = JSON.stringify(initVal);
      fieldRow.appendChild(inp);
      readers.push(() => {
        const raw = inp.value.trim();
        if (!raw) return [key, null];
        let parsed: unknown;
        try {
          parsed = JSON.parse(raw);
        } catch {
          throw new Error(`'${key}' must be valid JSON`);
        }
        return [key, parsed];
      });
    } else {
      const inp = host.el('input', {
        type: 'text',
        class: 'pg-search',
        style: 'min-width:0;width:100%;',
        'data-group-config-field': key,
      }) as HTMLInputElement;
      if (typeof initVal === 'string') inp.value = initVal;
      fieldRow.appendChild(inp);
      readers.push(() => [key, inp.value === '' && current[key] !== undefined ? null : inp.value || undefined]);
    }
    wrap.appendChild(fieldRow);
  }

  const saveBtn = createButton({
    label: 'Save Config',
    variant: 'outlined',
    size: 'sm',
    disabled: busy,
    onClick: () => {
      errEl.hidden = true;
      const patch: Record<string, unknown> = {};
      try {
        for (const rd of readers) {
          const [k, v] = rd();
          if (v !== undefined) patch[k] = v;
        }
      } catch (e) {
        errEl.textContent = e instanceof Error ? e.message : String(e);
        errEl.hidden = false;
        return;
      }
      const saveDoor = TwoWay<void, void>({
        id: 'plugin_graph.save_group_config',
        label: `Save config for ${gd.name}`,
        capabilities: ['store.write'],
        run: () => onSave(gd.name, gd.scope, patch),
      });
      void propose(saveDoor, undefined);
    },
  });
  saveBtn.querySelector('button')?.setAttribute('data-group-config-save', gd.name);
  wrap.append(errEl, saveBtn);
  return createSection({
    title: 'Group Parameters',
    count: entries.length,
    collapsible: false,
    content: wrap,
  });
}

function renderLiveWireSection(
  host: PluginGraphHostAdapter,
  pattern: string,
  events: PluginLiveWireEvent[],
  paused: boolean,
  onTogglePause?: () => void,
): HTMLElement {
  const matched = events.filter((ev) => ev?.kind && eventTopicMatchesPattern(pattern, ev.kind));
  const box = host.el('div', {
    class: 'pg-wire-box',
    'data-live-wire-inspector': '1',
    'data-wire-topic': pattern,
  });
  const hdr = host.el('div', { class: 'pg-wire-hdr' });
  const countBadge = createBadge(`${matched.length} events`);
  countBadge.setAttribute('data-live-wire-count', String(matched.length));
  hdr.append(
    host.el('strong', {}, 'Live Event Wire'),
    countBadge,
    createBadge(paused ? 'paused' : 'live', { variant: 'state', state: paused ? 'idle' : 'ok' }),
  );
  if (onTogglePause) {
    const pBtn = createButton({
      label: paused ? 'Resume' : 'Pause',
      variant: 'outlined',
      size: 'sm',
      onClick: onTogglePause,
    });
    pBtn.style.marginLeft = 'auto';
    pBtn.querySelector('button')?.setAttribute('data-action', 'wire-toggle-pause');
    hdr.appendChild(pBtn);
  }
  box.appendChild(hdr);
  const list = host.el('div', { class: 'pg-wire-list', 'data-live-wire-events': '1' });
  if (!matched.length) {
    list.appendChild(
      host.el('div', { class: 'w-muted' }, `Listening on /api/events for '${pattern}'…`),
    );
  } else {
    for (const ev of matched.slice(-20).reverse()) {
      const det = host.el('details', { class: 'pg-schema-details', 'data-wire-event-kind': ev.kind });
      const seqLabel = ev.seq != null ? `#${ev.seq} ` : '';
      const actorLabel = ev.actor ? ` · ${ev.actor}` : '';
      det.appendChild(host.el('summary', {}, `${seqLabel}${ev.kind}${actorLabel}`));
      det.appendChild(
        host.el('pre', { class: 'pg-schema-pre' }, JSON.stringify(ev.payload ?? ev, null, 2)),
      );
      list.appendChild(det);
    }
  }
  box.appendChild(list);
  return box;
}

export function renderInspector(
  host: PluginGraphHostAdapter,
  target: HTMLElement,
  opts: {
    node: PluginGraphNode | null;
    pluginRow: PluginRecordRow | null;
    graph: PluginGraphPayload;
    nodeMap: Map<string, PluginGraphNode>;
    pendingPlugins: Set<string>;
    liveEvents?: PluginLiveWireEvent[];
    wirePaused?: boolean;
    onToggleWirePause?: () => void;
    onSelectNode: (id: string | null) => void;
    onTogglePlugin: (name: string, enabled: boolean) => void;
    onToggleGroup?: (group: string, enabled: boolean, opts?: GroupToggleOptions) => void;
    onSaveGroupConfig?: (group: string, scope: string, patch: Record<string, unknown>) => void;
    onRestartPlugin: (name: string) => void;
    onRemovePlugin: (name: string) => void;
  },
): void {
  target.innerHTML = '';
  const { node, pluginRow, graph, nodeMap, onSelectNode } = opts;
  if (!node) {
    target.appendChild(
      createStateCard({
        state: 'empty',
        title: 'Nothing selected',
        message:
          'Hover any node or edge to preview connections. Click a plugin, event, tool, table, or widget to inspect schemas and blast radius.',
      }),
    );
    return;
  }

  const hdr = host.el('div', { class: 'pg-insp-hdr' });
  hdr.append(
    createBadge(shortKindBadge(node.kind)),
    host.el('span', { class: 'pg-insp-title' }, node.label),
  );
  if (node.status) {
    const stBadge = createBadge(node.status, { variant: 'state', state: pluginBadgeState(node.status) });
    stBadge.classList.add('w-plugin-state', node.status);
    hdr.appendChild(stBadge);
  }
  const clr = createButton({ label: 'Clear', variant: 'ghost', size: 'sm', onClick: () => onSelectNode(null) });
  clr.style.marginLeft = 'auto';
  hdr.appendChild(clr);
  target.appendChild(hdr);

  if (node.kind === 'plugin' && pluginRow) {
    const p = pluginRow;
    const d = p.details || null;
    const imp = p.impact || null;
    const rt = p.runtime || null;
    const busy = opts.pendingPlugins.has(p.name);

    if (d?.description || p.description) {
      target.appendChild(host.el('div', { class: 'w-settings-desc' }, d?.description || p.description || ''));
    }
    target.appendChild(host.el('div', { class: 'w-settings-path' }, p.path));

    const toggleDoor = TwoWay<void, void>({
      id: 'plugin_graph.toggle',
      label: `${p.enabled ? 'Disable' : 'Enable'} ${p.name}`,
      capabilities: ['store.write'],
      run: () => opts.onTogglePlugin(p.name, !p.enabled),
    });
    const restartDoor = TwoWay<void, void>({
      id: 'plugin_graph.restart',
      label: `Restart ${p.name}`,
      capabilities: ['store.write'],
      run: () => opts.onRestartPlugin(p.name),
    });
    const removeDoor = TwoWay<void, void>({
      id: 'plugin_graph.remove',
      label: `Remove ${p.name}`,
      capabilities: ['store.write'],
      run: () => opts.onRemovePlugin(p.name),
    });

    const isBuiltin = p.source === 'builtin';
    const isConfigDisabled = Boolean(p.config_disabled);
    const lockTitle = isBuiltin
      ? 'Built-in core plugin (managed by host runtime)'
      : isConfigDisabled
        ? `Disabled in config.toml ([plugins.${p.name}].enabled = false); edit config.toml to re-enable`
        : undefined;
    const actRow = host.el('div', { class: 'w-card-actions' });
    const toggleBtn = createButton({
      label: isConfigDisabled ? 'Disabled in config' : p.enabled ? 'Disable' : 'Enable',
      variant: p.enabled ? 'outlined' : 'filled',
      size: 'sm',
      disabled: busy || isBuiltin || isConfigDisabled,
      title: lockTitle,
      onClick: () => { if (!isBuiltin && !isConfigDisabled) void propose(toggleDoor, undefined); },
    });
    toggleBtn.querySelector('button')?.setAttribute('data-inspector-action', 'toggle');
    const restartBtn = createButton({
      label: 'Restart',
      variant: 'outlined',
      size: 'sm',
      disabled: isBuiltin || isConfigDisabled || !p.enabled || busy,
      title: lockTitle,
      onClick: () => { if (!isBuiltin && !isConfigDisabled) void propose(restartDoor, undefined); },
    });
    restartBtn.querySelector('button')?.setAttribute('data-inspector-action', 'restart');
    actRow.append(toggleBtn, restartBtn);
    if (!isBuiltin) {
      const rmBtn = createButton({
        label: 'Remove',
        variant: 'danger',
        size: 'sm',
        disabled: busy,
        onClick: () => { void propose(removeDoor, undefined); },
      });
      rmBtn.querySelector('button')?.setAttribute('data-inspector-action', 'remove');
      actRow.appendChild(rmBtn);
    }
    if (rt?.pid != null) actRow.appendChild(createBadge(`PID ${rt.pid}`));
    if (rt && rt.restarts > 0) actRow.appendChild(createBadge(`restarts ${rt.restarts}`));
    target.appendChild(actRow);

    if (rt?.last_error || p.manifest_error) {
      target.appendChild(createBanner({ tone: 'bad', message: rt?.last_error || p.manifest_error || '' }));
    }
    for (const warn of d?.contract_warnings || []) {
      target.appendChild(createBanner({ tone: 'bad', message: warn }));
    }

    if (d?.allowed_capabilities?.length) {
      const chips = host.el('div', { class: 'pg-chip-list' });
      for (const c of d.allowed_capabilities) chips.appendChild(createBadge(c));
      target.appendChild(createSection({ title: 'Granted Capabilities', count: d.allowed_capabilities.length, collapsible: false, content: chips }));
    }

    if (imp) {
      const impBox = host.el('div', { class: 'pg-impact-box', 'data-plugin-impact': p.name });
      impBox.appendChild(host.el('div', { class: 'imp-section-title' }, 'What Goes Dark If Disabled'));
      for (const msg of imp.broken_requires || []) {
        impBox.appendChild(createBanner({ tone: 'bad', message: msg }));
      }
      for (const msg of [
        ...(imp.dangling_listeners || []),
        ...(imp.orphan_emitters || []),
        ...(imp.incomplete_state_keys || []),
      ]) {
        impBox.appendChild(createBanner({ tone: 'warn', message: msg }));
      }
      if ((imp.co_toggle_group?.length || 0) > 1) {
        impBox.appendChild(
          host.el('div', { class: 'w-muted' }, `Coupled groups: ${(imp.co_toggle_group || []).join(', ')}`),
        );
      }
      const darkChips: Array<{ id: string; label: string }> = [
        ...imp.downstream_plugins.map((dp) => ({ id: `plugin:${dp}`, label: `plugin:${dp}` })),
        ...imp.downstream_widgets.map((dw) => ({ id: `widget:${dw}`, label: `widget:${dw}` })),
        ...imp.tools.map((t) => ({ id: `tool:${t}`, label: `tool:${t}` })),
        ...imp.owned_tables.map((tbl) => ({ id: `table:${tbl}`, label: `table:${tbl}` })),
        ...imp.emitted_events.map((ev) => ({ id: `event:${ev}`, label: `event:${ev}` })),
        ...imp.widgets.map((w) => ({ id: `widget:${w}`, label: `widget:${w}` })),
        ...imp.layouts.map((l) => ({ id: `layout:${l}`, label: `layout:${l}` })),
        ...imp.models.map((m) => ({ id: `model:${m}`, label: `model:${m}` })),
      ];
      if (darkChips.length) {
        const wrap = host.el('div', { class: 'pg-chip-list' });
        for (const dc of darkChips) {
          wrap.appendChild(createButton({
            label: dc.label,
            variant: 'outlined',
            size: 'sm',
            className: 'pg-chip is-impact',
            onClick: () => { if (nodeMap.has(dc.id)) onSelectNode(dc.id); },
          }));
        }
        impBox.appendChild(wrap);
      } else {
        impBox.appendChild(
          host.el('div', { class: 'w-settings-desc' }, 'No downstream tools, tables, or plugins depend on this plugin.'),
        );
      }
      target.appendChild(impBox);
    }

    if (d?.tools?.length) {
      const tList = host.el('div', { style: 'display:flex;flex-direction:column;gap:5px;' });
      for (const t of d.tools) {
        const det = host.el('details', { class: 'pg-schema-details' });
        det.appendChild(
          host.el(
            'summary',
            {},
            `${t.name}${t.permitted ? '' : ' [denied]'}${t.timeout_ms ? ` · ${t.timeout_ms}ms` : ''}`,
          ),
        );
        if (t.description) det.appendChild(host.el('div', { class: 'w-settings-desc' }, t.description));
        det.appendChild(host.el('pre', { class: 'pg-schema-pre' }, JSON.stringify(t.parameters, null, 2)));
        tList.appendChild(det);
      }
      target.appendChild(createSection({ title: 'Tools', count: d.tools.length, collapsible: false, content: tList }));
    }

    if (d?.callbacks?.length) {
      const wrap = host.el('div', { class: 'pg-chip-list' });
      for (const cb of d.callbacks) {
        const eid = `event:${cb.pattern}`;
        wrap.appendChild(createButton({
          label: `${cb.pattern} (${cb.mode}, p${cb.priority}${cb.delivery === 'reliable' ? ', reliable' : ''})`,
          variant: 'outlined',
          size: 'sm',
          className: `pg-chip${cb.permitted ? '' : ' is-denied'}`,
          onClick: () => { if (nodeMap.has(eid)) onSelectNode(eid); },
        }));
      }
      target.appendChild(createSection({ title: 'Callbacks', count: d.callbacks.length, collapsible: false, content: wrap }));
    }

    if (d?.tables?.length) {
      const tbList = host.el('div', { style: 'display:flex;flex-direction:column;gap:5px;' });
      for (const tbl of d.tables) {
        const det = host.el('details', { class: 'pg-schema-details' });
        det.appendChild(
          host.el(
            'summary',
            {},
            `${tbl.name} [${tbl.access}]${tbl.core_table ? ' · core' : ''}${tbl.permitted ? '' : ' · denied'}`,
          ),
        );
        if (tbl.columns.length) {
          const cols = tbl.columns.map((c) => `${c.name}: ${c.type}${c.nullable ? '?' : ''}`).join(', ');
          det.appendChild(host.el('pre', { class: 'pg-schema-pre' }, `PK: ${tbl.primary_key || 'id'}\nColumns: ${cols}`));
        }
        tbList.appendChild(det);
      }
      target.appendChild(createSection({ title: 'Store Tables', count: d.tables.length, collapsible: false, content: tbList }));
    }

    const extraGroups: Array<[string, Array<{ id: string; label: string; isDenied?: boolean }>]> = [
      ['Emits', (d?.emits || []).map((ev) => ({ id: `event:${ev}`, label: ev }))],
      ['Widgets', (d?.widgets || []).map((w) => ({ id: `widget:${w.id}`, label: `${w.kind} (${w.mode})`, isDenied: !w.permitted }))],
      ['Layouts', (d?.layouts || []).map((l) => ({ id: `layout:${l.id}`, label: l.name, isDenied: !l.permitted }))],
      ['Skills', (d?.skills || []).map((s) => ({ id: `skill:${p.name}:${s.name}`, label: s.name, isDenied: !s.permitted }))],
      ['Models', (d?.models || []).map((m) => ({ id: `model:${m.name}`, label: `${m.name} (${m.schemes.join(', ')})`, isDenied: !m.permitted }))],
      ['Sources', (d?.sources || []).map((s) => ({ id: `source:${p.name}:${s.name}`, label: s.name }))],
    ];
    for (const [label, items] of extraGroups) {
      const g = renderChipGroup(host, label, items, onSelectNode);
      if (g) target.appendChild(g);
    }
    const stReads = (d?.state_reads || []).map((k) => ({
      id: `state:${d?.scope || 'agent'}:${k}`,
      label: `read ${k}`,
    }));
    const stWrites = (d?.state_writes || []).map((k) => ({
      id: `state:${d?.scope || 'agent'}:${k}`,
      label: `write ${k}`,
    }));
    const stGroup = renderChipGroup(host, 'State Keys', [...stWrites, ...stReads], onSelectNode);
    if (stGroup) target.appendChild(stGroup);

    if (d?.requires?.length) {
      const reqChips = host.el('div', { class: 'pg-chip-list' });
      for (const r of d.requires) reqChips.appendChild(createBadge(r));
      target.appendChild(
        createSection({ title: 'Requires', count: d.requires.length, collapsible: false, content: reqChips }),
      );
    }

    if (d?.groups?.length) {
      const gList = host.el('div', {
        style: 'display:flex;flex-direction:column;gap:5px;',
        'data-plugin-groups': p.name,
      });
      for (const gd of d.groups) {
        const gRow = host.el('div', { class: 'pg-group-row', 'data-plugin-group-row': gd.name });
        gRow.append(
          host.el('strong', { style: 'font-family:ui-monospace,monospace;' }, gd.name),
          createBadge(gd.scope),
          createBadge(gd.kind),
          createBadge(gd.enabled ? 'enabled' : 'disabled', {
            variant: 'state',
            state: gd.enabled ? 'ok' : 'idle',
          }),
        );
        if (gd.name !== p.name) {
          const jumpBtn = createButton({
            label: 'Inspect',
            variant: 'ghost',
            size: 'sm',
            onClick: () => onSelectNode(`group:${gd.scope}:${gd.name}`),
          });
          jumpBtn.querySelector('button')?.setAttribute('data-inspect-jump', `group:${gd.scope}:${gd.name}`);
          gRow.appendChild(jumpBtn);
        }
        const ctrls = renderGroupToggleControls(host, gd, opts.pendingPlugins, opts.onToggleGroup);
        if (ctrls) gRow.appendChild(ctrls);
        gList.appendChild(gRow);
      }
      target.appendChild(
        createSection({ title: 'Plugin Groups', count: d.groups.length, collapsible: false, content: gList }),
      );
    }
    return;
  }

  if (node.kind === 'group') {
    const scope = typeof node.meta?.scope === 'string' ? (node.meta.scope as 'agent' | 'store') : 'agent';
    const gd =
      (graph.groups || []).find((g) => g.name === node.label && g.scope === scope) || null;
    if (node.sublabel) target.appendChild(host.el('div', { class: 'w-settings-desc' }, node.sublabel));
    if (gd?.description) target.appendChild(host.el('div', { class: 'w-settings-desc' }, gd.description));
    if (gd) {
      const ctrls = renderGroupToggleControls(host, gd, opts.pendingPlugins, opts.onToggleGroup);
      if (ctrls) target.appendChild(ctrls);
      for (const f of gd.findings || []) {
        target.appendChild(createBanner({ tone: f.severity === 'error' ? 'bad' : 'warn', message: f.message }));
      }
      const impBox = renderGroupImpactBox(host, gd.name, gd.disable_impact);
      if (impBox) target.appendChild(impBox);
      const cfgEditor = renderGroupConfigEditor(
        host,
        gd,
        opts.pendingPlugins,
        opts.onSaveGroupConfig,
      );
      if (cfgEditor) target.appendChild(cfgEditor);
      if (gd.funcs?.length) {
        const fList = host.el('div', {
          style: 'display:flex;flex-direction:column;gap:5px;',
          'data-group-funcs': '1',
        });
        for (const fn of gd.funcs) {
          const det = host.el('details', { class: 'pg-schema-details', 'data-func-name': fn.name });
          det.appendChild(
            host.el(
              'summary',
              {},
              `${fn.name}${fn.is_tool ? ' [tool]' : ''} · p=${fn.priority}`,
            ),
          );
          const lines: string[] = [];
          if (fn.on?.length) lines.push(`on: ${fn.on.join(', ')}`);
          if (fn.emits?.length) lines.push(`emits: ${fn.emits.join(', ')}`);
          if (fn.state_reads?.length) lines.push(`reads: ${fn.state_reads.join(', ')}`);
          if (fn.state_writes?.length) lines.push(`writes: ${fn.state_writes.join(', ')}`);
          if (fn.requires?.length) lines.push(`requires: ${fn.requires.join(', ')}`);
          det.appendChild(host.el('pre', { class: 'pg-schema-pre' }, lines.join('\n') || 'no hooks'));
          fList.appendChild(det);
        }
        target.appendChild(
          createSection({ title: 'Funcs', count: gd.funcs.length, collapsible: false, content: fList }),
        );
      }
      const groupChips: Array<[string, Array<{ id: string; label: string }>]> = [
        ['Subscribes (on)', (gd.on || []).filter((e) => e !== '*').map((e) => ({ id: `event:${e}`, label: e }))],
        ['Emits', [...(gd.emits || []), ...(gd.lifecycle_emits || [])].map((e) => ({ id: `event:${e}`, label: e }))],
        ['State Writes', (gd.state_writes || []).map((k) => ({ id: `state:${gd.scope}:${k}`, label: k }))],
        ['State Reads', (gd.state_reads || []).map((k) => ({ id: `state:${gd.scope}:${k}`, label: k }))],
      ];
      for (const [title, items] of groupChips) {
        const el = renderChipGroup(host, title, items, onSelectNode);
        if (el) target.appendChild(el);
      }
    }
    return;
  }

  if (node.sublabel) target.appendChild(host.el('div', { class: 'w-settings-desc' }, node.sublabel));
  if (typeof node.meta?.description === 'string' && node.meta.description) {
    target.appendChild(host.el('div', { class: 'w-settings-desc' }, node.meta.description));
  }

  if (node.kind === 'event' || node.kind === 'state_key') {
    const matchingFindings = (graph.report?.findings || []).filter(
      (f) => f.subject === node.label,
    );
    for (const f of matchingFindings) {
      target.appendChild(
        createBanner({ tone: f.severity === 'error' ? 'bad' : 'warn', message: f.message }),
      );
    }
  }
  if (node.kind === 'event') {
    target.appendChild(
      renderLiveWireSection(
        host,
        node.label,
        opts.liveEvents || [],
        Boolean(opts.wirePaused),
        opts.onToggleWirePause,
      ),
    );
  }

  const upstream = graph.edges
    .filter((e) => e.dst === node.id)
    .map((e) => ({ id: e.src, label: `${nodeMap.get(e.src)?.label || e.src} (${e.label})` }));
  const downstream = graph.edges
    .filter((e) => e.src === node.id)
    .map((e) => ({ id: e.dst, label: `${nodeMap.get(e.dst)?.label || e.dst} (${e.label})` }));
  const upEl = renderChipGroup(host, 'Upstream Producers', upstream, onSelectNode);
  if (upEl) target.appendChild(upEl);
  const downEl = renderChipGroup(host, 'Downstream Consumers', downstream, onSelectNode);
  if (downEl) target.appendChild(downEl);

  if (node.meta && Object.keys(node.meta).length) {
    const det = host.el('details', { class: 'pg-schema-details', open: 'open' });
    det.appendChild(host.el('summary', {}, 'Metadata & Schema'));
    det.appendChild(host.el('pre', { class: 'pg-schema-pre' }, JSON.stringify(node.meta, null, 2)));
    target.appendChild(det);
  }
}
