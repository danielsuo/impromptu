interface SkillPreview {
  name: string;
  text: string;
}

(() => {
  type ImpNumHost = ImpApi & { fmtNumber: (v: unknown, opts?: Intl.NumberFormatOptions) => string };
  const W = (window.TMUX_WIDGETS = window.TMUX_WIDGETS || {});
  const I = (): ImpNumHost => window.IMP! as ImpNumHost;
  const C = (): ImpComponentApi => I().ui() as ImpComponentApi;
  const fmtNum = (v: unknown): string => I().fmtNumber(v);
  const fmtCount = (n: number, singular: string, plural?: string): string =>
    `${fmtNum(n)} ${n === 1 ? singular : plural || `${singular}s`}`;

  interface SkillPathApiResult {
    ok: boolean;
    status: number;
    error?: string;
    skill_path?: SkillPathRow;
  }

  async function apiAddSkillPath(path: string): Promise<SkillPathApiResult> {
    const res = await I().api<{ ok?: boolean; skill_path?: SkillPathRow; error?: string }>(
      '/api/skills/paths',
      { body: { path } },
    );
    return {
      ok: Boolean(res.ok && res.data?.ok),
      status: res.status,
      error: res.data?.error,
      skill_path: res.data?.skill_path,
    };
  }

  async function apiToggleSkillPath(id: string, enabled: boolean): Promise<SkillPathApiResult> {
    const res = await I().api<{ ok?: boolean; error?: string }>('/api/skills/paths/toggle', {
      body: { id, enabled },
    });
    return {
      ok: Boolean(res.ok && res.data?.ok),
      status: res.status,
      error: res.data?.error,
    };
  }

  async function apiRemoveSkillPath(id: string): Promise<SkillPathApiResult> {
    const res = await I().api<{ ok?: boolean; error?: string }>('/api/skills/paths', {
      method: 'DELETE',
      body: { id },
    });
    return {
      ok: Boolean(res.ok && res.data?.ok),
      status: res.status,
      error: res.data?.error,
    };
  }

  function makeSkillBtn(
    label: string,
    attrs: Record<string, string | null | undefined>,
    onClick: (e: MouseEvent) => void,
  ): HTMLElement {
    const createButton = C().createButton;
    if (typeof createButton === 'function') {
      const cls = attrs.class || '';
      const isPrimary = cls.includes('active');
      const isDanger = cls.includes('danger');
      const el = createButton({
        label,
        variant: isPrimary ? 'filled' : isDanger ? 'danger' : 'outlined',
        size: 'sm',
        className: cls || undefined,
        disabled: Boolean(attrs.disabled),
        onClick,
      });
      const target = el.querySelector('button') || el;
      for (const [k, v] of Object.entries(attrs)) {
        if (k === 'class' || k === 'disabled' || k === 'title' || v == null) continue;
        target.setAttribute(k, v);
      }
      if (attrs.title) target.setAttribute('title', attrs.title);
      return el;
    }
    const clean: Record<string, string> = { type: 'button', class: 'w-btn' };
    for (const [k, v] of Object.entries(attrs)) {
      if (v != null) clean[k] = v;
    }
    const btn = I().el('button', clean, label);
    btn.onclick = onClick;
    return btn;
  }

  interface SkillPathRowRefs {
    sp: SkillPathRow;
    codeEl: HTMLElement;
    srcPill: HTMLElement;
    statePill: HTMLElement;
    countSpan: HTMLElement;
    toggleBtn: HTMLElement;
  }

  function mountSkillPathsCard(opts?: {
    onBanner?: (banner: { kind: 'ok' | 'err' | 'info'; text: string }) => void;
    onMutated?: () => Promise<void> | void;
    shortenPath?: (path: string) => string;
    formatError?: (status: number, serverErr: string | undefined, action: string) => string;
  }): {
    card: HTMLElement;
    update: (paths: SkillPathRow[]) => void;
    focusInput: () => void;
  } {
    const shorten = opts?.shortenPath || ((p: string) => p);
    const fmtErr =
      opts?.formatError ||
      ((status: number, err: string | undefined, action: string) =>
        err || `${action} failed (HTTP ${status})`);
    const notify = (kind: 'ok' | 'err' | 'info', text: string): void => {
      if (opts?.onBanner) opts.onBanner({ kind, text });
      else I().toast(text, kind === 'err' ? 'err' : 'ok');
    };
    const afterMutate = async (): Promise<void> => {
      await opts?.onMutated?.();
      void I().refresh?.();
    };

    let draft = '';
    const rowMap = new WeakMap<HTMLElement, SkillPathRowRefs>();
    const card = I().el('div', { class: 'w-card', 'data-skill-paths-card': '1' });
    const countEl = typeof C().createBadge === 'function'
      ? C().createBadge!('0')
      : I().el('span', { class: 'pill' }, '0');
    countEl.setAttribute('data-skill-paths-count', '1');
    const top = I().el('div', { class: 'w-card-top' });
    top.append(I().el('strong', {}, 'Skill paths (SKILL.md)'), countEl);

    const form = I().el('div', { class: 'w-inline-form', 'data-skill-path-add-form': '1' });
    const input = I().el('input', {
      type: 'text',
      value: draft,
      placeholder: 'Path to skills directory or SKILL.md',
      'aria-label': 'Skill directory or SKILL.md path',
      'data-skill-path-input': '1',
    }) as HTMLInputElement;
    input.oninput = () => {
      draft = input.value;
    };

    const addFn = async (): Promise<void> => {
      const path = input.value.trim();
      if (!path) {
        notify('err', 'Enter a skills directory or SKILL.md path.');
        return;
      }
      const res = await apiAddSkillPath(path);
      if (!res.ok) {
        notify('err', fmtErr(res.status, res.error, 'Add skill path'));
        return;
      }
      draft = '';
      input.value = '';
      notify('ok', `Added skill path '${res.skill_path?.path || path}'.`);
      await afterMutate();
    };

    form.append(
      input,
      makeSkillBtn('Add skill path', { class: 'active', 'data-action': 'skill-path-add' }, () => {
        void addFn();
      }),
    );

    const listEl = I().el('div', { class: 'w-list', 'data-skill-paths-list': '1' });
    const emptyCard = C().createStateCard!({
      state: 'empty',
      title: 'No custom skill paths added',
      message:
        'Built-in and [skills].paths remain active; add a skills directory or SKILL.md path above.',
      actionLabel: '+ Add skill path',
      onAction: () => {
        input.focus();
      },
    });
    card.append(top, form, listEl, emptyCard);

    function createRow(sp: SkillPathRow): HTMLElement {
      const row = I().el('div', { class: 'w-card', 'data-skill-path-row': sp.id });
      const rowTop = I().el('div', { class: 'w-card-top' });
      const codeEl = I().el('code', {}, sp.path);
      const srcPill = typeof C().createBadge === 'function'
        ? C().createBadge!('')
        : I().el('span', { class: 'pill' }, '');
      const statePill = typeof C().createBadge === 'function'
        ? C().createBadge!('', { variant: 'state', state: 'idle' })
        : I().el('span', { class: 'pill' }, '');
      statePill.setAttribute('data-skill-path-state', sp.id);
      const countSpan = I().el('span', { class: 'w-muted' }, '');
      rowTop.append(codeEl, srcPill, statePill, countSpan);

      const refs: SkillPathRowRefs = {
        sp,
        codeEl,
        srcPill,
        statePill,
        countSpan,
        toggleBtn: I().el('span', {}),
      };
      const toggleBtn = makeSkillBtn(
        sp.enabled ? 'Disable' : 'Enable',
        { 'data-action': 'skill-path-toggle', 'data-skill-path-id': sp.id },
        () => {
          const cur = refs.sp;
          void (async () => {
            const res = await apiToggleSkillPath(cur.id, !cur.enabled);
            if (!res.ok) {
              notify('err', fmtErr(res.status, res.error, 'Toggle skill path'));
              return;
            }
            notify('ok', `Skill path '${cur.path}' ${!cur.enabled ? 'enabled' : 'disabled'}.`);
            await afterMutate();
          })();
        },
      );
      const removeBtn = makeSkillBtn(
        'Remove',
        { 'data-action': 'skill-path-remove', 'data-skill-path-id': sp.id },
        () => {
          const cur = refs.sp;
          void (async () => {
            const res = await apiRemoveSkillPath(cur.id);
            if (!res.ok) {
              notify('err', fmtErr(res.status, res.error, 'Remove skill path'));
              return;
            }
            notify('ok', `Removed skill path '${cur.path}'.`);
            await afterMutate();
          })();
        },
      );
      refs.toggleBtn = toggleBtn;
      const actions = I().el('div', { class: 'w-card-actions' });
      actions.append(toggleBtn, removeBtn);
      row.append(rowTop, actions);
      rowMap.set(row, refs);
      patchRow(row, sp);
      return row;
    }

    function patchRow(row: HTMLElement, sp: SkillPathRow): void {
      const refs = rowMap.get(row);
      if (!refs) return;
      refs.sp = sp;
      row.setAttribute('data-skill-path-enabled', sp.enabled ? '1' : '0');
      const shortPath = shorten(sp.path);
      if (refs.codeEl.textContent !== shortPath) refs.codeEl.textContent = shortPath;
      if (refs.codeEl.getAttribute('title') !== sp.path) refs.codeEl.setAttribute('title', sp.path);
      const srcText = sp.source || 'ui';
      if (refs.srcPill.textContent !== srcText) refs.srcPill.textContent = srcText;
      if (refs.statePill.tagName === 'IMP-BADGE') {
        refs.statePill.setAttribute('state', sp.enabled ? 'ok' : 'idle');
      } else {
        const nextCls = `pill ${sp.enabled ? 'active' : ''}`;
        if (refs.statePill.className !== nextCls) refs.statePill.className = nextCls;
      }
      const nextSt = sp.enabled ? 'enabled' : 'disabled';
      if (refs.statePill.textContent !== nextSt) refs.statePill.textContent = nextSt;
      const cntTxt = fmtCount(sp.skills_count ?? 0, 'skill');
      if (refs.countSpan.textContent !== cntTxt) refs.countSpan.textContent = cntTxt;
      const toggleLabel = sp.enabled ? 'Disable' : 'Enable';
      const innerBtn = refs.toggleBtn.querySelector('button') || refs.toggleBtn;
      if (innerBtn.textContent !== toggleLabel) innerBtn.textContent = toggleLabel;
    }

    function update(paths: SkillPathRow[]): void {
      const countTxt = `${paths.length}`;
      if (countEl.textContent !== countTxt) countEl.textContent = countTxt;
      if (document.activeElement !== input && input.value !== draft) {
        input.value = draft;
      }
      const existing = new Map<string, HTMLElement>();
      Array.from(listEl.children).forEach((ch) => {
        const el = ch as HTMLElement;
        const k = el.dataset.skillPathRow;
        if (k) existing.set(k, el);
      });
      const keep = new Set<string>();
      const desired: HTMLElement[] = [];
      for (const sp of paths) {
        keep.add(sp.id);
        let el = existing.get(sp.id);
        if (el) {
          patchRow(el, sp);
        } else {
          el = createRow(sp);
        }
        desired.push(el);
      }
      for (const [k, el] of existing) {
        if (!keep.has(k)) el.remove();
      }
      for (let i = 0; i < desired.length; i++) {
        const cur = listEl.children[i];
        if (cur !== desired[i]) listEl.insertBefore(desired[i], cur || null);
      }
      listEl.hidden = paths.length === 0;
      emptyCard.hidden = paths.length > 0;
    }

    return {
      card,
      update,
      focusInput: () => input.focus(),
    };
  }

  window.IMP_SKILLS_PATHS = {
    mount: mountSkillPathsCard,
  };

  const previews = new Map<string, SkillPreview>();
  const pathDrafts = new Map<string, string>();
  const pathsExpanded = new Map<string, boolean>();
  const selectedAgents = new Map<string, string>();
  const skillQueries = new Map<string, string>();
  const listScrollTops = new Map<string, number>();
  const hookedAbortSignals = new WeakSet<AbortSignal>();
  const paneCaches = new Map<
    string,
    { root: HTMLElement; fullSig: string; listEl: HTMLElement | null }
  >();

  const SKILLS_CSS_ID = 'imp-skills-widget-css';
  if (typeof document !== 'undefined' && !document.getElementById(SKILLS_CSS_ID)) {
    const css = document.createElement('style');
    css.id = SKILLS_CSS_ID;
    css.textContent = `@layer widgets {
      .w-skills-root {
        display: flex; flex-direction: column; gap: 6px;
        height: 100%; min-height: 0;
      }
      .w-skills-root > .imp-toolbar,
      .w-skills-root > [data-skills-filter],
      .w-skills-paths-details { flex: 0 0 auto; }
      .w-skills-list {
        flex: 1 1 220px; min-height: 180px; overflow-y: auto;
      }
      .w-skills-paths-details {
        border-top: 1px solid var(--imp-hairline, var(--bd));
        padding-top: 6px; margin-top: 2px;
      }
      .w-skills-paths-summary {
        display: flex; align-items: center; justify-content: space-between; gap: 8px;
        cursor: pointer; list-style: none; user-select: none;
        font-size: var(--imp-fs-xs, 12px); font-weight: 600; color: var(--muted);
        padding: 4px 2px;
      }
      .w-skills-paths-summary::-webkit-details-marker { display: none; }
      .w-skills-paths-summary-title { display: inline-flex; align-items: center; gap: 6px; }
      .w-skills-paths-details[open] .w-skills-paths-caret { transform: rotate(90deg); }
      .w-skills-paths-caret { display: inline-block; transition: transform 140ms ease; font-size: 10px; }
      .w-skills-paths-body { padding-top: 6px; max-height: 190px; overflow-y: auto; }
    }`;
    document.head.appendChild(css);
  }

  function openSkillsSettings(): void {
    const closeBtn = document.querySelector<HTMLButtonElement>(
      '.w-popup-backdrop .imp-popup-close, [data-action="popup-close"]',
    );
    if (closeBtn) closeBtn.click();
    const host = window as unknown as { IMP_OPEN_SETTINGS?: () => Promise<boolean> };
    if (typeof host.IMP_OPEN_SETTINGS === 'function') {
      void host.IMP_OPEN_SETTINGS();
    } else {
      void I().runCmd?.({ cmd: 'select-window', target: 'settings' });
    }
  }

  function renderSkillPathsSection(host: HTMLElement, paneId: string, st: StoreState): void {
    const skillPaths = st.skill_paths || [];
    const details = I().el('details', {
      class: 'w-skills-paths-details',
      'data-skills-paths-details': '1',
      ...(pathsExpanded.get(paneId) ? { open: 'open' } : {}),
    }) as HTMLDetailsElement;
    details.ontoggle = () => {
      pathsExpanded.set(paneId, details.open);
    };

    const summary = I().el('summary', { class: 'w-skills-paths-summary' });
    const summaryTitle = I().el(
      'span',
      { class: 'w-skills-paths-summary-title' },
      I().el('span', { class: 'w-skills-paths-caret', 'aria-hidden': 'true' }, '▸'),
      `Skill paths (${fmtNum(skillPaths.length)})`,
    );
    const settingsLink = I().el(
      'button',
      { type: 'button', class: 'w-link', 'data-action': 'skills-open-settings' },
      'Manage paths in Settings →',
    );
    settingsLink.onclick = (ev: MouseEvent) => {
      ev.preventDefault();
      ev.stopPropagation();
      openSkillsSettings();
    };
    summary.append(summaryTitle, settingsLink);
    details.appendChild(summary);

    const inner = I().el('div', { class: 'w-stack w-skills-paths-body', 'data-skills-widget-paths': '1' });

    const form = I().el('div', { class: 'w-inline-form' });
    const draft = pathDrafts.get(paneId) || '';
    const inp = I().el('input', {
      type: 'text',
      value: draft,
      placeholder: 'Path to skills directory or SKILL.md',
      'aria-label': 'Add skill path',
      'data-skills-widget-path-input': '1',
    }) as HTMLInputElement;
    inp.value = draft;
    inp.oninput = () => {
      pathDrafts.set(paneId, inp.value);
    };
    const addBtn = I().el(
      'button',
      { type: 'button', class: 'imp-btn is-primary', 'data-action': 'skills-widget-path-add' },
      'Add',
    );
    addBtn.onclick = async () => {
      const path = inp.value.trim();
      if (!path) {
        I().toast('Enter a skills directory or SKILL.md path', 'err');
        return;
      }
      const res = await apiAddSkillPath(path);
      if (!res.ok) {
        I().toast(res.error || 'Add skill path failed', 'err');
        return;
      }
      pathDrafts.set(paneId, '');
      I().toast(`Added skill path ${path}`, 'ok');
      void I().refresh?.();
    };
    form.append(inp, addBtn);
    inner.appendChild(form);

    const pList = I().el('div', { class: 'w-list' });
    for (const sp of skillPaths) {
      const toggleBtn = I().el(
        'button',
        { type: 'button', class: 'imp-btn', 'data-action': 'skills-widget-path-toggle', 'data-skill-path-id': sp.id },
        sp.enabled ? 'Disable' : 'Enable',
      );
      toggleBtn.onclick = async () => {
        const res = await apiToggleSkillPath(sp.id, !sp.enabled);
        I().toast(
          res.ok ? `${!sp.enabled ? 'Enabled' : 'Disabled'} ${sp.path}` : res.error || 'Toggle failed',
          res.ok ? 'ok' : 'err',
        );
        void I().refresh?.();
      };
      const rmBtn = I().el(
        'button',
        { type: 'button', class: 'imp-btn', 'data-action': 'skills-widget-path-remove', 'data-skill-path-id': sp.id },
        'Remove',
      );
      rmBtn.onclick = async () => {
        const res = await apiRemoveSkillPath(sp.id);
        I().toast(
          res.ok ? `Removed ${sp.path}` : res.error || 'Remove failed',
          res.ok ? 'ok' : 'err',
        );
        void I().refresh?.();
      };
      pList.appendChild(
        C().createItemRow!({
          tags: [
            I().el('code', {}, sp.path),
            C().createBadge!(sp.enabled ? 'enabled' : 'disabled', {
              variant: 'state',
              state: sp.enabled ? 'done' : 'muted',
            }),
          ],
          trailing: I().el('div', { class: 'w-card-actions' }, toggleBtn, rmBtn),
          subtitle: `${sp.source || 'ui'} · ${fmtCount(sp.skills_count ?? 0, 'skill')}`,
        }),
      );
    }
    if (!skillPaths.length) {
      pList.appendChild(
        C().createStateCard!({
          state: 'empty',
          title: 'No skill paths registered',
          message: 'Add a directory or SKILL.md path above.',
        }),
      );
    }
    inner.appendChild(pList);
    details.appendChild(inner);
    host.appendChild(details);
  }

  function buildSkillRows(
    aid: string,
    rows: AgentSkillState[],
    skillsMap: Map<string, SkillDefinition>,
    roleMap: Map<string, RoleSkillRule>,
    pkey: string,
  ): { list: HTMLElement; rowItems: Array<{ el: HTMLElement; hay: string }>; emptyFilterCard: HTMLElement } {
    const list = I().el('div', {
      class: 'w-list w-skills-list',
      'data-skills-list': '1',
      style: 'flex: 1 1 220px; min-height: 180px; overflow-y: auto;',
    });
    const rowItems: Array<{ el: HTMLElement; hay: string }> = [];
    for (const r of rows) {
      const sk: Partial<SkillDefinition> = skillsMap.get(r.skill) || {};
      const rr = roleMap.get(r.skill);
      const ov = r.override_state;
      const eff =
        ov === 'enabled' ? true : ov === 'disabled' ? false : rr ? Boolean(rr.enabled) : true;
      const cb = I().el('input', { type: 'checkbox', 'aria-label': `Enable skill ${r.skill}` });
      cb.checked = eff;
      cb.onchange = () => {
        void I().api(`/api/agents/${encodeURIComponent(aid)}/skills`, {
          body: {
            skill: r.skill,
            override_state: cb.checked ? 'enabled' : 'disabled',
            expected_version: r.version,
          },
        });
      };
      const btn = I().el('button', { type: 'button', class: 'w-link' }, r.skill);
      btn.onclick = async () => {
        const res = await I().api<{ content?: string; error?: string }>(
          `/api/skill_content?agent=${encodeURIComponent(aid)}&name=${encodeURIComponent(r.skill)}`,
        );
        previews.set(pkey, {
          name: r.skill,
          text: (res.data && res.data.content) || (res.data && res.data.error) || '(empty)',
        });
        if (window.TMUX_RERENDER) window.TMUX_RERENDER();
      };
      const rowEl = C().createItemRow!({
        leading: cb,
        tags: [btn],
        trailing: ov
          ? C().createBadge!(ov)
          : I().el('span', { class: 'w-muted' }, 'default'),
        subtitle: sk.description || sk.source || '',
      });
      const hay = `${r.skill} ${sk.description || ''} ${sk.source || ''}`.toLowerCase();
      rowItems.push({ el: rowEl, hay });
      list.appendChild(rowEl);
    }
    const emptyFilterCard = C().createStateCard!({
      state: 'empty',
      title: 'No matching skills',
      message: 'Try clearing or shortening your skill filter.',
    });
    emptyFilterCard.hidden = true;
    list.appendChild(emptyFilterCard);
    if (!rows.length) {
      list.appendChild(
        C().createStateCard!({
          state: 'empty',
          title: 'No skills synced for this agent',
          message: 'Register a skill path below or sync skills for this role.',
        }),
      );
    }
    return { list, rowItems, emptyFilterCard };
  }

  const renderSkills = (body: HTMLElement, pane: TmuxPane): void => {
    body.dataset.preserveDom = 'skills';
    const mountSignal = (
      window as unknown as { IMP_CURRENT_MOUNT_META?: { signal?: AbortSignal } | null }
    ).IMP_CURRENT_MOUNT_META?.signal;
    if (mountSignal && !hookedAbortSignals.has(mountSignal)) {
      hookedAbortSignals.add(mountSignal);
      mountSignal.addEventListener(
        'abort',
        () => {
          paneCaches.delete(pane.id);
          listScrollTops.delete(pane.id);
        },
        { once: true },
      );
    }
    const st = I().state();
    const agents = st.agents || [];
    const specAgent =
      pane.spec && typeof pane.spec.agent_id === 'string' && pane.spec.agent_id
        ? pane.spec.agent_id
        : '';
    const storedAgent = selectedAgents.get(pane.id) || '';
    const aid =
      (storedAgent && agents.some((a) => a.id === storedAgent) ? storedAgent : '') ||
      specAgent ||
      (agents[0] && agents[0].id) ||
      '';
    const pathsSig = (st.skill_paths || [])
      .map((p) => `${p.id}:${p.enabled ? 1 : 0}:${p.skills_count ?? 0}:${p.version ?? 0}`)
      .join('|');
    const cached = paneCaches.get(pane.id);
    if (!aid) {
      const emptySig = `empty::${pathsSig}`;
      if (cached && cached.fullSig === emptySig) {
        if (cached.root.parentElement !== body || body.children.length !== 1) {
          body.replaceChildren(cached.root);
        }
        return;
      }
      const root = I().el('div', { class: 'w-skills-root', 'data-skills-root': '1' });
      root.appendChild(
        C().createStateCard!({
          state: 'info',
          title: 'No agent selected',
          message: 'Select an agent to inspect and toggle synced skills.',
        }),
      );
      renderSkillPathsSection(root, pane.id, st);
      body.replaceChildren(root);
      paneCaches.set(pane.id, { root, fullSig: emptySig, listEl: null });
      return;
    }
    const pkey = `${pane.id}:${aid}`;
    const agent: Partial<AgentSummary> = agents.find((a) => a.id === aid) || {};
    const role = I().agentRole(agent);
    const roleRows = (st.role_skills || []).filter((r) => r.role === role);
    const rows = (st.agent_skills || [])
      .filter((r) => r.agent === aid)
      .sort((a, b) => a.skill.localeCompare(b.skill));
    const preview = previews.get(pkey);
    const fullSig = [
      aid,
      role,
      agents.map((a) => a.id).join(','),
      rows.map((r) => `${r.skill}:${r.version ?? 0}:${r.override_state ?? ''}`).join('|'),
      roleRows.map((r) => `${r.skill}:${r.enabled ? 1 : 0}`).join('|'),
      (st.skills || [])
        .map((s) => `${s.name}:${s.description || ''}:${s.source || ''}`)
        .join('|'),
      pathsSig,
      preview ? `${preview.name}:${preview.text}` : '',
    ].join('::');

    if (cached && cached.fullSig === fullSig) {
      if (cached.root.parentElement !== body || body.children.length !== 1) {
        body.replaceChildren(cached.root);
      }
      const savedTop = listScrollTops.get(pane.id) || 0;
      if (cached.listEl && savedTop > 0 && cached.listEl.scrollTop !== savedTop) {
        cached.listEl.scrollTop = savedTop;
        requestAnimationFrame(() => {
          if (cached.listEl?.isConnected) cached.listEl.scrollTop = savedTop;
        });
      }
      return;
    }

    const root = I().el('div', { class: 'w-skills-root', 'data-skills-root': '1' });
    const skillsMap = new Map<string, SkillDefinition>((st.skills || []).map((s) => [s.name, s]));
    const roleMap = new Map(roleRows.map((r) => [r.skill, r]));

    const rstBtn = I().el('button', { type: 'button', class: 'imp-btn' }, 'Reset');
    rstBtn.onclick = async () => {
      const res = await I().api(`/api/agents/${encodeURIComponent(aid)}/skills`, {
        method: 'DELETE',
      });
      I().toast(res.ok ? `Reset skills for ${aid}` : 'Reset failed', res.ok ? 'ok' : 'err');
    };
    const countPill = I().el('span', { class: 'w-count imp-num', 'data-skills-count': '1' }, fmtCount(rows.length, 'skill'));
    const agentCtrl =
      agents.length > 1
        ? (() => {
            const sel = I().el('select', {
              'aria-label': 'Select agent',
              'data-skills-agent-select': '1',
            }) as HTMLSelectElement;
            for (const a of agents) {
              const opt = I().el('option', { value: a.id }, a.id) as HTMLOptionElement;
              if (a.id === aid) opt.selected = true;
              sel.appendChild(opt);
            }
            sel.onchange = () => {
              selectedAgents.set(pane.id, sel.value);
              if (window.TMUX_RERENDER) window.TMUX_RERENDER();
            };
            return sel;
          })()
        : I().el('strong', {}, aid);
    const bar = C().createToolbar!([agentCtrl, countPill], [rstBtn]);

    const query = (skillQueries.get(pane.id) || '').trim();
    const filterInp = I().el('input', {
      type: 'search',
      value: skillQueries.get(pane.id) || '',
      placeholder: 'Filter skills by name or description…',
      'aria-label': 'Filter skills',
      'data-skills-filter': '1',
      style: 'width:100%;margin-bottom:2px;',
    }) as HTMLInputElement;
    filterInp.value = skillQueries.get(pane.id) || '';

    const { list, rowItems, emptyFilterCard } = buildSkillRows(aid, rows, skillsMap, roleMap, pkey);
    const applyFilter = (qRaw: string): void => {
      const ql = qRaw.trim().toLowerCase();
      let shown = 0;
      for (const item of rowItems) {
        const match = !ql || item.hay.includes(ql);
        item.el.hidden = !match;
        if (match) shown += 1;
      }
      emptyFilterCard.hidden = rows.length === 0 || shown > 0;
      countPill.textContent = ql
        ? `${fmtNum(shown)} of ${fmtCount(rows.length, 'skill')}`
        : fmtCount(rows.length, 'skill');
    };
    filterInp.oninput = () => {
      skillQueries.set(pane.id, filterInp.value);
      applyFilter(filterInp.value);
    };
    if (query) applyFilter(query);

    if (preview) {
      list.style.minHeight = '120px';
      list.style.maxHeight = '180px';
    }
    root.append(bar, filterInp, list);
    if (preview) {
      const closeBtn = I().el('button', { type: 'button', class: 'imp-btn' }, 'Close');
      closeBtn.onclick = () => {
        previews.delete(pkey);
        if (window.TMUX_RERENDER) window.TMUX_RERENDER();
      };
      root.append(
        C().createToolbar!([I().el('span', { class: 'w-count' }, `Preview: ${preview.name}`)], [closeBtn]),
        I().el('pre', { class: 'w-pre' }, preview.text),
      );
    }
    renderSkillPathsSection(root, pane.id, st);
    list.addEventListener(
      'scroll',
      () => {
        listScrollTops.set(pane.id, list.scrollTop);
      },
      { passive: true },
    );
    body.replaceChildren(root);
    const savedTop = listScrollTops.get(pane.id) || 0;
    if (savedTop > 0) {
      list.scrollTop = savedTop;
      requestAnimationFrame(() => {
        if (list.isConnected) list.scrollTop = savedTop;
      });
    }
    paneCaches.set(pane.id, { root, fullSig, listEl: list });
  };

  const reg = I()?.registerWidget;
  if (typeof reg === 'function') {
    reg({ kind: 'skills', title: 'Skills', preserveDom: true, render: renderSkills });
  } else {
    W['skills'] = renderSkills as unknown as TmuxWidgetFn;
  }
})();
