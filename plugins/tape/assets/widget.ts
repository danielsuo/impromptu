interface AgentStreamState {
  entries: TraceRow[];
  seenSeq: Set<number>;
  lastSeq: number;
  ready: boolean;
  fetchedHistory: boolean;
  needsCatchup: boolean;
  es: EventSource | null;
  wasAtBottom: boolean;
  scrollTop: number | null;
}

(() => {
  type ImpNumHost = ImpApi & {
    fmtNumber: (v: unknown, opts?: Intl.NumberFormatOptions) => string;
  };
  const W = (window.TMUX_WIDGETS = window.TMUX_WIDGETS || {});
  const I = (): ImpNumHost => window.IMP! as ImpNumHost;
  const C = (): ImpComponentApi => I().ui() as ImpComponentApi;
  const fmtNum = (v: unknown): string => I().fmtNumber(v);
  const streams = new Map<string, AgentStreamState>();
  const MAX_ENTRIES = 300;
  const BOTTOM_SLOP_PX = 28;

  function ensureStyles(): void {
    if (document.getElementById('imp-tape-traj-css')) return;
    const st = document.createElement('style');
    st.id = 'imp-tape-traj-css';
    st.textContent = `
      .w-traj-log { flex: 1; min-height: 0; overflow: auto; display: flex; flex-direction: column; gap: 8px; padding-right: 2px; }
      .w-traj-turn { border: 1px solid var(--bd); border-radius: 7px; background: var(--surface); padding: 7px 9px; display: flex; flex-direction: column; gap: 6px; }
      .w-traj-turn.is-live { border-color: var(--accent); }
      .w-traj-turn-hdr { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; font-size: var(--imp-fs-xs, 12px); }
      .w-traj-items { display: flex; flex-direction: column; gap: 5px; }
      .w-traj-block { border-radius: 6px; padding: 6px 8px; border: 1px solid var(--bd); font-size: var(--imp-fs-xs, 12px); }
      .w-traj-thought { background: var(--soft); color: var(--muted); }
      .w-traj-chunk { background: var(--surface); color: var(--fg); }
      .w-traj-block-hdr { font-size: var(--imp-fs-xs, 12px); font-weight: 600; color: var(--muted); margin-bottom: 3px; display: flex; align-items: center; gap: 6px; }
      .w-traj-text { white-space: pre-wrap; word-break: break-word; font-family: ui-monospace, monospace; font-size: var(--imp-fs-xs, 12px); line-height: 1.4; margin: 0; }
      .w-traj-chunk .w-traj-text { font-family: inherit; }
      .w-traj-code { display: block; white-space: pre-wrap; word-break: break-word; font-family: ui-monospace, monospace; font-size: var(--imp-fs-xs, 12px); line-height: 1.38; color: var(--muted); margin-top: 2px; }
    `;
    document.head.appendChild(st);
  }

  function isNearBottom(el: HTMLElement | null): boolean {
    if (!el) return true;
    return el.scrollHeight - el.clientHeight - el.scrollTop <= BOTTOM_SLOP_PX;
  }

  function getStream(aid: string): AgentStreamState {
    let s = streams.get(aid);
    if (!s) {
      s = {
        entries: [],
        seenSeq: new Set<number>(),
        lastSeq: 0,
        ready: false,
        fetchedHistory: false,
        needsCatchup: false,
        es: null,
        wasAtBottom: true,
        scrollTop: null,
      };
      streams.set(aid, s);
    }
    return s;
  }

  function pruneStreams(activeAid: string): void {
    if (streams.size <= 8) return;
    const mounted = new Set<string>(
      [...document.querySelectorAll('[data-traj-agent]')]
        .map((n) => n.getAttribute('data-traj-agent'))
        .filter((v): v is string => Boolean(v)),
    );
    mounted.add(activeAid);
    for (const [aid, entry] of streams.entries()) {
      if (streams.size <= 8) break;
      if (!mounted.has(aid)) {
        try {
          if (entry.es) entry.es.close();
        } catch {
          // Ignore close errors while pruning streams.
        }
        streams.delete(aid);
      }
    }
  }

  function recordEntry(state: AgentStreamState, row: TraceRow): boolean {
    if (!row || typeof row !== 'object') return false;
    const seq = row.seq != null ? Number(row.seq) : null;
    if (seq != null && !Number.isNaN(seq)) {
      if (state.seenSeq.has(seq)) return false;
      state.seenSeq.add(seq);
      if (seq > state.lastSeq) state.lastSeq = seq;
    }
    const len = state.entries.length;
    const last = len ? state.entries[len - 1] : null;
    if (seq == null || !last || last.seq == null || Number(last.seq) <= seq) {
      state.entries.push(row);
    } else {
      const idx = state.entries.findIndex(
        (x) => x.seq != null && Number(x.seq) > seq,
      );
      if (idx < 0) state.entries.push(row);
      else state.entries.splice(idx, 0, row);
    }
    while (state.entries.length > MAX_ENTRIES) {
      const dropped = state.entries.shift();
      if (dropped && dropped.seq != null)
        state.seenSeq.delete(Number(dropped.seq));
    }
    return true;
  }

  function mountedNodes(aid: string): HTMLElement[] {
    return [
      ...document.querySelectorAll<HTMLElement>('[data-traj-agent]'),
    ].filter((n) => n.getAttribute('data-traj-agent') === aid);
  }

  function findTurnCard(logEl: HTMLElement, tk: string): HTMLElement | null {
    for (const child of Array.from(logEl.children)) {
      if (
        child instanceof HTMLElement &&
        child.getAttribute('data-traj-turn') === tk
      ) {
        return child;
      }
    }
    return null;
  }

  function fetchBackfill(
    aid: string,
    sinceSeq: number,
    reset: boolean,
  ): AgentStreamState {
    const state = getStream(aid);
    if (state.es) {
      try {
        state.es.close();
      } catch {
        // Ignore close errors before opening a new stream.
      }
      state.es = null;
    }
    if (reset) {
      state.entries = [];
      state.seenSeq.clear();
      state.lastSeq = 0;
      state.ready = false;
      state.fetchedHistory = false;
    }
    state.needsCatchup = false;
    pruneStreams(aid);
    const limit = reset || !state.fetchedHistory ? 60 : 200;
    const since = Math.max(0, Number(sinceSeq) || 0);
    const es = new EventSource(
      `/api/agents/${encodeURIComponent(aid)}/trajectory?since=${since}&limit=${limit}`,
    );
    state.es = es;
    let dirty = false;
    es.addEventListener('trace', (ev: MessageEvent<string>) => {
      if (state.es !== es) return;
      try {
        const row = JSON.parse(ev.data) as TraceRow;
        if (recordEntry(state, row)) dirty = true;
        state.ready = true;
      } catch {
        // Ignore malformed trace line.
      }
    });
    const finish = (): void => {
      if (state.es !== es) return;
      state.ready = true;
      state.fetchedHistory = true;
      try {
        es.close();
      } catch {
        // Ignore close errors.
      }
      state.es = null;
      const mounted = mountedNodes(aid);
      if (dirty || mounted.some((b) => !b.querySelector('.w-traj-turn'))) {
        rerenderMounted(aid);
      }
    };
    es.addEventListener('ready', finish);
    es.onerror = () => {
      if (state.es === es && es.readyState === EventSource.CLOSED) finish();
    };
    return state;
  }

  function renderSkillChips(p: Record<string, unknown>): HTMLDivElement {
    const items = Array.isArray(p.skills) ? (p.skills as TraceSkillChip[]) : [];
    const wrap = I().el('div', {class: 'imp-row-top'});
    if (!items.length) {
      wrap.appendChild(I().el('span', {class: 'w-muted'}, 'none'));
      return wrap;
    }
    for (const it of items) {
      const meta = [it.origin, it.trigger].filter(Boolean).join('/');
      const title = [
        it.matched ? `matched: ${it.matched}` : '',
        it.via ? `via: ${it.via}` : it.source ? `source: ${it.source}` : '',
      ]
        .filter(Boolean)
        .join('\n');
      const label = meta ? `${it.name || ''} (${meta})` : it.name || '';
      wrap.appendChild(C().createBadge!(label, {title}));
    }
    return wrap;
  }

  function turnKeyFor(e: TraceRow): string {
    if (e.turn != null) return String(e.turn);
    if (e.turn_id != null) return String(e.turn_id);
    return '?';
  }

  function payloadObj(e: TraceRow): Record<string, unknown> {
    return e && typeof e.payload === 'object' && e.payload !== null
      ? e.payload
      : {};
  }

  function turnDoneStatus(e: TraceRow, p: Record<string, unknown>): string {
    if (e.kind === 'turn.preempted') return 'preempted';
    return String(p.status || 'completed');
  }

  function badgeStateForStatus(st: string): string {
    if (st === 'live') return 'working';
    if (st === 'error' || st === 'denied') return 'error';
    if (st === 'preempted') return 'stale';
    return 'done';
  }

  function createTurnCard(turnKey: string): HTMLDivElement {
    const card = I().el('div', {
      class: 'w-traj-turn is-live',
      'data-traj-turn': turnKey,
    });
    const statusBadge = C().createBadge!('live', {
      variant: 'state',
      state: 'working',
    });
    statusBadge.setAttribute('data-traj-status', '1');
    const seqLbl = I().el(
      'span',
      {class: 'w-muted w-traj-turn-seq imp-num'},
      '',
    );
    const hdr = I().el(
      'div',
      {class: 'w-traj-turn-hdr'},
      I().el('strong', {}, `Turn ${turnKey}`),
      statusBadge,
      I().el('span', {class: 'imp-spacer'}),
      seqLbl,
    );
    const items = I().el('div', {class: 'w-traj-items'});
    card.append(hdr, items);
    return card;
  }

  function updateTurnCardStatus(
    card: HTMLElement,
    statusText: string,
    seq?: number,
  ): void {
    const badge = card.querySelector('[data-traj-status]');
    if (badge) {
      badge.textContent = statusText;
      badge.setAttribute('variant', 'state');
      badge.setAttribute('state', badgeStateForStatus(statusText));
    }
    card.classList.toggle('is-live', statusText === 'live');
    if (seq != null) {
      const seqLbl = card.querySelector('.w-traj-turn-seq');
      if (seqLbl) seqLbl.textContent = `#${fmtNum(seq)}`;
    }
  }

  function unwrapPayloadObject(
    raw: Record<string, unknown>,
  ): Record<string, unknown> {
    if (typeof raw.value === 'string') {
      const trimmed = raw.value.trim();
      if (trimmed.startsWith('{') && trimmed.endsWith('}')) {
        try {
          const parsed = JSON.parse(trimmed);
          if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
            return parsed as Record<string, unknown>;
          }
        } catch {
          /* fall back to outer object */
        }
      }
    }
    return raw;
  }

  function summarizeEventPayload(
    kind: string,
    raw: Record<string, unknown>,
  ): string {
    const p = unwrapPayloadObject(raw);
    const kindLower = String(kind || '').toLowerCase();
    const asText = (v: unknown): string => {
      if (typeof v === 'string') return v.trim();
      if (typeof v === 'number' || typeof v === 'boolean') return String(v);
      return '';
    };
    if (kindLower === 'app.start' || kindLower === 'session.start') {
      const parts: string[] = [];
      const rt = asText(p.runtime_id ?? p.runtimeId);
      parts.push(rt ? `Runtime #${rt} started` : 'Runtime started');
      const model = asText(p.model);
      if (model) parts.push(`model ${model}`);
      const role = asText(p.role);
      if (role) parts.push(`role ${role}`);
      const principal = asText(p.principal ?? p.agent_id ?? p.agentId);
      if (principal) parts.push(principal);
      return parts.join(' · ');
    }
    if (kindLower === 'app.shutdown' || kindLower === 'app.stop') {
      const parts: string[] = [];
      const rt = asText(p.runtime_id ?? p.runtimeId);
      parts.push(rt ? `Runtime #${rt} stopped` : 'Runtime stopped');
      const reason = asText(p.reason ?? p.status ?? p.error);
      if (reason) parts.push(reason);
      return parts.join(' · ');
    }
    const direct =
      asText(p.text) ||
      asText(p.error) ||
      asText(p.reason) ||
      asText(p.status) ||
      asText(p.message) ||
      asText(p.model);
    if (direct) return direct.slice(0, 160);
    const kvParts: string[] = [];
    for (const [k, v] of Object.entries(p)) {
      if (v === null || v === undefined || v === '') continue;
      if (
        typeof v === 'string' ||
        typeof v === 'number' ||
        typeof v === 'boolean'
      ) {
        const sv = String(v).trim();
        if (!sv) continue;
        kvParts.push(`${k}=${sv.length > 48 ? `${sv.slice(0, 47)}…` : sv}`);
      }
      if (kvParts.length >= 4) break;
    }
    if (kvParts.length) return kvParts.join(' · ').slice(0, 160);
    return Object.keys(p).length ? JSON.stringify(p).slice(0, 160) : '';
  }

  const TOOL_UI_ALIASES: Record<string, string> = {
    bash: 'bash',
    shell: 'bash',
    shell_dry_run: 'bash',
    run_shell_command: 'bash',
    read_file: 'read_file',
    read: 'read_file',
    edit_file: 'edit_file',
    write_file: 'edit_file',
    edit: 'edit_file',
    glob: 'glob',
    grep: 'grep',
    web_search: 'web_search',
    fetch: 'fetch',
    web_fetch: 'fetch',
    spawn: 'spawn',
    spawn_agent: 'spawn',
    send_message: 'spawn',
  };

  function canonicalToolUiFamily(raw: unknown): string | null {
    const s = typeof raw === 'string' ? raw.trim().toLowerCase() : '';
    if (!s) return null;
    return TOOL_UI_ALIASES[s] || null;
  }

  function resolveToolUiRenderer(
    name: string,
    declared?: unknown,
  ): string | null {
    const cleanDeclared = typeof declared === 'string' ? declared.trim() : '';
    if (cleanDeclared) {
      return canonicalToolUiFamily(cleanDeclared) || cleanDeclared;
    }
    const direct = canonicalToolUiFamily(name);
    if (direct) return direct;
    const trimmed = String(name || '').trim();
    if (trimmed.startsWith('mcp__')) {
      const rest = trimmed.slice('mcp__'.length);
      const sep = rest.indexOf('__');
      if (sep >= 0) {
        return canonicalToolUiFamily(rest.slice(sep + 2));
      }
    }
    return null;
  }

  function asRecord(v: unknown): Record<string, unknown> | null {
    if (v && typeof v === 'object' && !Array.isArray(v))
      return v as Record<string, unknown>;
    if (typeof v === 'string') {
      try {
        const parsed = JSON.parse(v);
        if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
          return parsed as Record<string, unknown>;
        }
      } catch {
        // Ignore non-JSON string args.
      }
    }
    return null;
  }

  function makeRawCodeEl(text: string): HTMLElement {
    return I().el('code', {class: 'w-traj-code', 'data-raw-code': '1'}, text);
  }

  function looksLikeRawJsonOrReminder(s: string): boolean {
    const t = s.trim();
    if (!t) return false;
    if (t.includes('<system-reminder>')) return true;
    return (
      (t.startsWith('{') && (t.endsWith('}') || t.includes('"'))) ||
      (t.startsWith('[') && (t.endsWith(']') || t.includes('{')))
    );
  }

  function unwrapPreviewText(raw: string): string {
    const t = raw.trim();
    if (t.startsWith('{') && t.endsWith('}')) {
      try {
        const parsed = JSON.parse(t) as Record<string, unknown>;
        if (parsed && typeof parsed === 'object') {
          const inner =
            parsed.text ?? parsed.message ?? parsed.title ?? parsed.summary;
          if (typeof inner === 'string' && inner.trim()) {
            return inner.replace(/\s+/g, ' ').trim();
          }
        }
      } catch {
        // Use raw preview below.
      }
    }
    return t.replace(/\s+/g, ' ').trim();
  }

  function formatTurnStartCard(rawText: string): {
    subtitle?: string;
    extra?: HTMLElement;
  } {
    const trimmed = String(rawText || '').trim();
    if (!trimmed) return {};
    if (trimmed.includes('<system-reminder>')) {
      const summaries: string[] = [];
      const previews: string[] = [];
      let parsedAll = true;
      const reminderRe =
        /<system-reminder>\s*([\s\S]*?)\s*<\/system-reminder>/g;
      let match: RegExpExecArray | null;
      let matchCount = 0;
      while ((match = reminderRe.exec(trimmed)) !== null) {
        matchCount += 1;
        const inner = match[1].trim();
        try {
          const obj = JSON.parse(inner) as Record<string, unknown>;
          if (!obj || typeof obj !== 'object' || Array.isArray(obj)) {
            parsedAll = false;
            continue;
          }
          const asStr = (v: unknown): string =>
            typeof v === 'string' ? v.trim() : '';
          const kind = asStr(obj.kind) || asStr(obj.type);
          const author = asStr(obj.author);
          const ch = asStr(obj.channel);
          const target =
            asStr(obj.target) || (ch ? `#${ch.replace(/^#/, '')}` : '');
          const route =
            author && target ? `${author} → ${target}` : author || target;
          const nodeId = asStr(obj.node_id) || asStr(obj.post_id);
          const hdr = [kind, route, nodeId].filter(Boolean).join(' · ');
          if (hdr) summaries.push(hdr);
          const prev = asStr(obj.preview);
          if (prev) {
            const cleanPrev = unwrapPreviewText(prev);
            if (cleanPrev) previews.push(cleanPrev);
          }
        } catch {
          parsedAll = false;
        }
      }
      const rest = trimmed.replace(reminderRe, ' ').replace(/\s+/g, ' ').trim();
      if (matchCount > 0 && parsedAll && (summaries.length || rest)) {
        const subtitle = rest
          ? (summaries.length ? `[${summaries[0]}] ${rest}` : rest).slice(
              0,
              180,
            )
          : summaries.join(' | ').slice(0, 180);
        const prevLine = previews.filter(Boolean).join(' | ');
        const extra = prevLine
          ? makeRawCodeEl(
              prevLine.length > 220 ? `${prevLine.slice(0, 219)}…` : prevLine,
            )
          : undefined;
        return {subtitle, extra};
      }
      return {
        extra: makeRawCodeEl(
          trimmed.length > 220 ? `${trimmed.slice(0, 219)}…` : trimmed,
        ),
      };
    }
    if (looksLikeRawJsonOrReminder(trimmed) || /[\r\n]/.test(trimmed)) {
      return {
        extra: makeRawCodeEl(
          trimmed.length > 220 ? `${trimmed.slice(0, 219)}…` : trimmed,
        ),
      };
    }
    return {subtitle: trimmed};
  }

  function formatToolCallCard(
    renderer: string | null,
    p: Record<string, unknown>,
  ): {subtitle?: string; extra?: HTMLElement} {
    const raw =
      p.args != null
        ? typeof p.args === 'string'
          ? p.args
          : JSON.stringify(p.args)
        : '';
    const fallbackRaw = raw ? raw.slice(0, 180) : undefined;
    const fallbackCard = (): {subtitle?: string; extra?: HTMLElement} =>
      fallbackRaw
        ? looksLikeRawJsonOrReminder(fallbackRaw) || /[\r\n]/.test(fallbackRaw)
          ? {extra: makeRawCodeEl(fallbackRaw)}
          : {subtitle: fallbackRaw}
        : {};
    const obj = asRecord(p.args);
    const str = (k: string): string =>
      obj && typeof obj[k] === 'string' ? String(obj[k]).trim() : '';
    const num = (k: string): string =>
      obj && obj[k] != null ? String(obj[k]) : '';
    if (renderer === 'bash') {
      const cmd = str('command') || str('cmd');
      const cwd = str('cwd');
      const timeout = num('timeout_seconds') || num('timeout_ms');
      const meta = [
        cwd ? `cwd ${cwd}` : '',
        timeout ? `timeout ${timeout}` : '',
      ].filter(Boolean);
      const extra = meta.length
        ? I().el('div', {class: 'w-muted imp-num'}, meta.join(' · '))
        : undefined;
      if (cmd) {
        if (/[\r\n]|\\n\\n/.test(cmd)) {
          return {
            subtitle: meta.length ? meta.join(' · ') : undefined,
            extra: makeRawCodeEl(`$ ${cmd}`.slice(0, 220)),
          };
        }
        return {subtitle: `$ ${cmd}`.slice(0, 220), extra};
      }
      const fb = fallbackCard();
      return {subtitle: fb.subtitle, extra: fb.extra || extra};
    }
    if (renderer === 'read_file') {
      const fp = str('file_path') || str('path');
      const off = num('offset');
      const lim = num('limit');
      const span = off || lim ? ` (L${off || '1'}${lim ? `+${lim}` : ''})` : '';
      return fp ? {subtitle: `${fp}${span}`.slice(0, 220)} : fallbackCard();
    }
    if (renderer === 'edit_file') {
      const fp = str('file_path') || str('path');
      const mode = str('mode') || 'edit';
      const oldLen = str('old_string').length;
      const newLen = str('new_string').length;
      const diff = oldLen || newLen ? ` (-${oldLen}/+${newLen} chars)` : '';
      return fp
        ? {subtitle: `${mode} ${fp}${diff}`.slice(0, 220)}
        : fallbackCard();
    }
    if (renderer === 'glob' || renderer === 'grep') {
      const pat = str('pattern');
      const scope = str('path') || str('glob');
      const text = [pat, scope ? `in ${scope}` : ''].filter(Boolean).join(' ');
      return text ? {subtitle: text.slice(0, 220)} : fallbackCard();
    }
    if (renderer === 'web_search' || renderer === 'fetch') {
      const target = str('query') || str('url');
      return target ? {subtitle: target.slice(0, 220)} : fallbackCard();
    }
    if (renderer === 'spawn') {
      const target = str('target') || str('agent');
      const input = str('input') || str('prompt');
      const text = target ? (input ? `${target}: ${input}` : target) : input;
      return text ? {subtitle: text.slice(0, 220)} : fallbackCard();
    }
    return fallbackCard();
  }

  function formatToolDoneCard(
    renderer: string | null,
    out: string,
  ): {subtitle?: string; extra?: HTMLElement} {
    if (!out) return {};
    if (
      renderer === 'bash' ||
      renderer === 'read_file' ||
      renderer === 'grep' ||
      renderer === 'glob'
    ) {
      const lines = out.split(/\r?\n/);
      const preview = lines.slice(0, 4).join('\n').slice(0, 260);
      const extra = I().el(
        'div',
        {class: 'w-traj-text', 'data-raw-code': '1'},
        preview,
      );
      const meta =
        renderer === 'read_file' || renderer === 'grep' || renderer === 'glob'
          ? `${lines.length} line${lines.length === 1 ? '' : 's'}`
          : undefined;
      return {subtitle: meta, extra};
    }
    if (looksLikeRawJsonOrReminder(out) || /[\r\n]|\\n\\n/.test(out)) {
      const preview = out.slice(0, 220);
      return {extra: makeRawCodeEl(out.length > 220 ? `${preview}…` : preview)};
    }
    return {subtitle: out.slice(0, 180)};
  }

  function renderNonStreamRow(e: TraceRow): HTMLElement | null {
    const p = payloadObj(e);
    const stepLbl = e.step != null ? `step ${fmtNum(e.step)}` : '';
    const trail = [stepLbl, e.seq != null ? `#${fmtNum(e.seq)}` : '']
      .filter(Boolean)
      .join(' · ');
    if (e.kind === 'skills.usage') {
      const stats = [
        p.injected_count != null
          ? `${fmtNum(p.injected_count)} injected`
          : null,
        p.loaded_count != null ? `${fmtNum(p.loaded_count)} loaded` : null,
      ]
        .filter(Boolean)
        .join(' · ');
      const extra = I().el('div', {class: 'w-stack'});
      if (stats)
        extra.appendChild(I().el('div', {class: 'w-muted imp-num'}, stats));
      extra.appendChild(renderSkillChips(p));
      return C().createItemRow!({
        tags: [C().createBadge!(e.kind)],
        trailing: I().el('span', {class: 'w-muted imp-num'}, trail),
        extra,
      });
    }
    if (e.kind === 'tool.call') {
      const name = String(p.name || p.tool || 'tool');
      const renderer = resolveToolUiRenderer(name, p.ui_renderer);
      const card = formatToolCallCard(renderer, p);
      const tags: HTMLElement[] = [
        C().createBadge!('tool.call'),
        C().createBadge!(name),
      ];
      if (renderer && renderer !== name.toLowerCase()) {
        tags.push(C().createBadge!(`inherits ${renderer}`));
      }
      const row = C().createItemRow!({
        tags,
        trailing: I().el('span', {class: 'w-muted imp-num'}, trail),
        subtitle: card.subtitle,
        extra: card.extra,
      });
      if (renderer) row.dataset.toolRenderer = renderer;
      if (renderer && renderer !== name.toLowerCase())
        row.dataset.toolInherits = renderer;
      return row;
    }
    if (e.kind === 'tool.done') {
      const name = String(p.name || p.tool || 'tool');
      const renderer = resolveToolUiRenderer(name, p.ui_renderer);
      const st = p.ok === false ? 'err' : 'ok';
      const ms = p.ms != null ? `${fmtNum(p.ms)}ms` : '';
      const out = p.output != null ? String(p.output) : '';
      const card = formatToolDoneCard(renderer, out);
      const tags: HTMLElement[] = [
        C().createBadge!('tool.done'),
        C().createBadge!(name),
        C().createBadge!(st, {
          variant: 'state',
          state: p.ok === false ? 'error' : 'working',
        }),
        ...(renderer && renderer !== name.toLowerCase()
          ? [C().createBadge!(`inherits ${renderer}`)]
          : []),
        ...(ms ? [I().el('span', {class: 'w-muted imp-num'}, ms)] : []),
      ];
      const row = C().createItemRow!({
        tags,
        trailing: I().el('span', {class: 'w-muted imp-num'}, trail),
        subtitle: card.subtitle,
        extra: card.extra,
      });
      if (renderer) row.dataset.toolRenderer = renderer;
      if (renderer && renderer !== name.toLowerCase())
        row.dataset.toolInherits = renderer;
      return row;
    }
    if (e.kind === 'turn.start') {
      const text = p.text || p.user_input || p.prompt || '';
      if (!text) return null;
      const card = formatTurnStartCard(String(text));
      return C().createItemRow!({
        tags: [C().createBadge!('turn.start')],
        trailing: I().el('span', {class: 'w-muted imp-num'}, trail),
        subtitle: card.subtitle,
        extra: card.extra,
      });
    }
    const summary = summarizeEventPayload(e.kind || 'trace', p);
    const summaryStr = summary ? String(summary) : '';
    const rawFallback =
      summaryStr &&
      (looksLikeRawJsonOrReminder(summaryStr) ||
        /[\r\n]|\\n\\n/.test(summaryStr));
    return C().createItemRow!({
      tags: [C().createBadge!(e.kind || 'trace')],
      trailing: I().el('span', {class: 'w-muted imp-num'}, trail),
      subtitle: rawFallback ? undefined : summaryStr || undefined,
      extra: rawFallback ? makeRawCodeEl(summaryStr) : undefined,
    });
  }

  function appendEntryToTurnCard(card: HTMLElement, e: TraceRow): void {
    const p = payloadObj(e);
    const items = card.querySelector('.w-traj-items');
    if (!items) return;
    if (e.seq != null) {
      const seqLbl = card.querySelector('.w-traj-turn-seq');
      if (seqLbl) seqLbl.textContent = `#${fmtNum(e.seq)}`;
    }
    if (e.kind === 'model.thought' || e.kind === 'model.chunk') {
      const text = String(p.text || '');
      if (!text) return;
      const stepKey = String(e.step != null ? e.step : 0);
      const last = items.lastElementChild;
      if (
        last instanceof HTMLElement &&
        last.dataset.blockKind === e.kind &&
        last.dataset.blockStep === stepKey
      ) {
        const pre = last.querySelector('.w-traj-text');
        if (pre) {
          pre.textContent += text;
          return;
        }
      }
      const cls =
        e.kind === 'model.thought'
          ? 'w-traj-block w-traj-thought'
          : 'w-traj-block w-traj-chunk';
      const label =
        e.kind === 'model.thought'
          ? `Thought · Step ${stepKey}`
          : `Response · Step ${stepKey}`;
      const blk = I().el(
        'div',
        {class: cls, 'data-block-kind': e.kind, 'data-block-step': stepKey},
        I().el('div', {class: 'w-traj-block-hdr'}, label),
        I().el(
          'div',
          e.kind === 'model.thought'
            ? {class: 'w-traj-text', 'data-raw-code': '1'}
            : {class: 'w-traj-text'},
          text,
        ),
      );
      items.appendChild(blk);
      return;
    }
    if (e.kind === 'step.start' || (e.kind === 'step.done' && !p.error)) {
      return;
    }
    if (e.kind === 'turn.done' || e.kind === 'turn.preempted') {
      updateTurnCardStatus(card, turnDoneStatus(e, p), e.seq);
      if (!p.error && !p.reason && !p.final_text) return;
    }
    const row = renderNonStreamRow(e);
    if (row) items.appendChild(row);
  }

  type TrajFilter = 'all' | 'errors_tools' | 'responses';

  function getBodyFilter(body: HTMLElement): TrajFilter {
    const f = body.dataset.trajFilter;
    return f === 'errors_tools' || f === 'responses' ? f : 'all';
  }

  function matchesTrajFilter(e: TraceRow, filter: TrajFilter): boolean {
    if (filter === 'all') return true;
    const p = payloadObj(e);
    if (filter === 'errors_tools') {
      return (
        e.kind === 'tool.call' ||
        e.kind === 'tool.done' ||
        e.kind === 'turn.preempted' ||
        Boolean(p.error) ||
        p.ok === false
      );
    }
    return (
      e.kind === 'model.chunk' ||
      e.kind === 'turn.start' ||
      ((e.kind === 'turn.done' || e.kind === 'turn.preempted') &&
        Boolean(p.final_text))
    );
  }

  function renderAllTurns(
    logEl: HTMLElement,
    state: AgentStreamState,
    aid: string,
    filter: TrajFilter = 'all',
  ): void {
    logEl.innerHTML = '';
    const entries = state.entries || [];
    if (!entries.length) {
      logEl.appendChild(
        state.ready
          ? C().createStateCard!({
              state: 'empty',
              title: `No trace entries yet for ${aid}`,
            })
          : C().createStateCard!({
              state: 'loading',
              title: 'Loading trajectory',
              message: `Streaming trace history for ${aid}`,
            }),
      );
      return;
    }
    const filtered = entries.filter((e) => matchesTrajFilter(e, filter));
    if (!filtered.length) {
      logEl.appendChild(
        C().createStateCard!({
          state: 'empty',
          title: 'No matching trace entries',
          message: 'Switch the filter back to All to view the full trajectory.',
        }),
      );
      return;
    }
    const cards = new Map<string, HTMLElement>();
    for (const e of filtered) {
      const tk = turnKeyFor(e);
      let card = cards.get(tk);
      if (!card) {
        card = createTurnCard(tk);
        cards.set(tk, card);
        logEl.appendChild(card);
      }
      appendEntryToTurnCard(card, e);
    }
  }

  function applyDeltaToMounted(aid: string, row: TraceRow): void {
    const state = getStream(aid);
    const nodes = mountedNodes(aid);
    for (const body of nodes) {
      const logEl = body.querySelector<HTMLElement>('.w-traj-log');
      if (!logEl) continue;
      const filter = getBodyFilter(body);
      const matches = matchesTrajFilter(row, filter);
      if (!matches) {
        if (row.kind === 'turn.done' || row.kind === 'turn.preempted') {
          const card = findTurnCard(logEl, turnKeyFor(row));
          if (card)
            updateTurnCardStatus(
              card,
              turnDoneStatus(row, payloadObj(row)),
              row.seq,
            );
        }
        continue;
      }
      const stick = isNearBottom(logEl);
      for (const ph of Array.from(
        logEl.querySelectorAll('.imp-empty, imp-state-card, imp-skeleton'),
      )) {
        ph.remove();
      }
      const tk = turnKeyFor(row);
      const lastCard = logEl.lastElementChild;
      let card = findTurnCard(logEl, tk);
      if (card && card !== lastCard) {
        renderAllTurns(logEl, state, aid, filter);
      } else {
        if (!card) {
          card = createTurnCard(tk);
          logEl.appendChild(card);
        }
        appendEntryToTurnCard(card, row);
      }
      if (stick) {
        logEl.scrollTop = logEl.scrollHeight;
        state.wasAtBottom = true;
      }
      state.scrollTop = logEl.scrollTop;
    }
  }

  function rerenderMounted(aid: string): void {
    const state = getStream(aid);
    const nodes = mountedNodes(aid);
    for (const body of nodes) {
      const logEl = body.querySelector<HTMLElement>('.w-traj-log');
      if (!logEl) continue;
      const stick = state.wasAtBottom !== false;
      renderAllTurns(logEl, state, aid, getBodyFilter(body));
      if (stick) {
        logEl.scrollTop = logEl.scrollHeight;
      } else if (state.scrollTop != null) {
        logEl.scrollTop = state.scrollTop;
      }
    }
  }

  window.TMUX_TRACE_DELTA = (row: TraceRow) => {
    const aid = row && row.agent_id;
    if (!aid) return;
    const state = getStream(aid);
    state.ready = true;
    if (!recordEntry(state, row)) return;
    applyDeltaToMounted(aid, row);
  };

  window.TMUX_TRACE_RESET = () => {
    for (const [aid, state] of streams.entries()) {
      state.needsCatchup = true;
      if (mountedNodes(aid).length) {
        fetchBackfill(aid, state.lastSeq, false);
      }
    }
  };

  function mountTrajectoryFeed(opts: {
    host: HTMLElement;
    feedEl: HTMLElement;
    toolbarHost?: HTMLElement | null;
    agentId: string;
    compact?: boolean;
  }): {setAgent: (aid: string) => void; destroy: () => void} {
    ensureStyles();
    const {host, feedEl, toolbarHost, compact} = opts;
    feedEl.classList.add('w-traj-log');
    const filterOpts: Array<{id: TrajFilter; label: string}> = [
      {id: 'all', label: 'All'},
      {id: 'errors_tools', label: 'Errors & Tools'},
      {id: 'responses', label: 'Responses'},
    ];
    let activeAid = opts.agentId;
    const chipBtns: HTMLButtonElement[] = [];

    const bindAgent = (nextAid: string): void => {
      activeAid = String(nextAid || '').trim();
      if (!activeAid) {
        host.removeAttribute('data-traj-agent');
        feedEl.innerHTML = '';
        feedEl.appendChild(
          C().createStateCard!({
            state: 'info',
            title: 'No agent selected',
            message: 'Select an agent to view its trajectory.',
          }),
        );
        return;
      }
      host.setAttribute('data-traj-agent', activeAid);
      const curFilter = getBodyFilter(host);
      host.dataset.trajFilter = curFilter;
      const streamState = getStream(activeAid);
      if (!streamState.fetchedHistory && !streamState.es) {
        fetchBackfill(activeAid, 0, false);
      } else if (streamState.needsCatchup && !streamState.es) {
        fetchBackfill(activeAid, streamState.lastSeq, false);
      }
      renderAllTurns(feedEl, streamState, activeAid, curFilter);
      if (streamState.entries.length > 0 || streamState.scrollTop != null) {
        requestAnimationFrame(() => {
          if (streamState.wasAtBottom !== false) {
            feedEl.scrollTop = feedEl.scrollHeight;
          } else if (streamState.scrollTop != null) {
            feedEl.scrollTop = streamState.scrollTop;
          }
        });
      }
    };

    const syncChips = (next: TrajFilter): void => {
      host.dataset.trajFilter = next;
      for (const b of chipBtns) {
        b.setAttribute(
          'aria-pressed',
          b.dataset.trajFilter === next ? 'true' : 'false',
        );
      }
      if (!activeAid) return;
      renderAllTurns(feedEl, getStream(activeAid), activeAid, next);
    };

    if (toolbarHost) {
      toolbarHost.innerHTML = '';
      const curFilter = getBodyFilter(host);
      for (const opt of filterOpts) {
        const chip = C().createChip!({
          label: opt.label,
          pressed: curFilter === opt.id,
          onClick: () => syncChips(opt.id),
        });
        chip.dataset.trajFilter = opt.id;
        chipBtns.push(chip);
      }
      const refBtn = C().createButton!({
        label: 'Refresh',
        variant: 'outlined',
        size: 'sm',
        onClick: () => {
          if (!activeAid) return;
          fetchBackfill(activeAid, 0, true);
          rerenderMounted(activeAid);
        },
      });
      const leftItems: Node[] = compact
        ? [
            I().el(
              'span',
              {class: 'w-muted', style: 'font-size:11px;font-weight:600'},
              'Trajectory',
            ),
            ...chipBtns,
          ]
        : [I().el('strong', {}, activeAid || 'Trajectory'), ...chipBtns];
      toolbarHost.appendChild(C().createToolbar!(leftItems, [refBtn]));
    }

    const onScroll = (): void => {
      if (!activeAid) return;
      const s = getStream(activeAid);
      s.wasAtBottom = isNearBottom(feedEl);
      s.scrollTop = feedEl.scrollTop;
    };
    feedEl.addEventListener('scroll', onScroll);
    bindAgent(activeAid);

    return {
      setAgent: (aid: string) => {
        if (aid === activeAid && host.getAttribute('data-traj-agent') === aid)
          return;
        bindAgent(aid);
      },
      destroy: () => {
        feedEl.removeEventListener('scroll', onScroll);
        host.removeAttribute('data-traj-agent');
      },
    };
  }

  window.IMP_MOUNT_TRAJECTORY_FEED = mountTrajectoryFeed;

  const renderTrajectory = (body: HTMLElement, pane: TmuxPane): void => {
    ensureStyles();
    const st = I().state();
    const aid =
      (pane.spec &&
        typeof pane.spec.agent_id === 'string' &&
        pane.spec.agent_id) ||
      (st.agents && st.agents[0] && st.agents[0].id) ||
      '';
    if (!aid) {
      body.appendChild(
        C().createStateCard!({
          state: 'info',
          title: 'No agent selected',
          message: 'Select an agent to view its trajectory.',
        }),
      );
      return;
    }
    const barHost = I().el('div', {class: 'w-traj-bar'});
    const logEl = C().createFeed
      ? C().createFeed!({items: []})
      : I().el('div', {});
    body.append(barHost, logEl);
    mountTrajectoryFeed({
      host: body,
      feedEl: logEl,
      toolbarHost: barHost,
      agentId: aid,
    });
  };

  const reg = I()?.registerWidget;
  if (typeof reg === 'function') {
    reg({kind: 'trajectory', title: 'Trajectory', render: renderTrajectory});
  } else {
    W['trajectory'] = renderTrajectory as unknown as TmuxWidgetFn;
  }
})();
