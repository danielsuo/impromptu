/** Runtime sandboxed iframe/ViewSpec mounting and OOP plugin widget table/event sync. */
(() => {
  window.IMP_INIT_SANDBOX = (ctx: RuntimeSandboxCtx): RuntimeSandboxHandle => {
    const W = (window.TMUX_WIDGETS = window.TMUX_WIDGETS || {});
    const loadedPluginScripts = new Map<string, { el: HTMLScriptElement; etag: string }>();
    const registeredPluginIframes = new Map<string, PluginWidgetDesc>();
    const activePluginFrames = new Map<string, PluginFrameEntry>();
    const pluginIframeWrapperKinds = new Set<string>();
    const pluginSpecWrapperKinds = new Set<string>();
    const pluginAddedSplitKinds = new Set<string>();
    const pluginModuleWidgetKinds = new Map<string, string>();
    let pluginWidgetLoadSeq = 0;
    let lastDisabledBuiltins: Set<string> | null = null;
    const BUILTIN_PLUGIN_WIDGET_KINDS: Record<string, string[]> = {
      tags: ['tags'],
      skills: ['skills'],
      tape: ['tape'],
      models: ['models', 'model-detail', 'quota', 'usage'],
    };

    async function fetchPluginWidgetTables(
      plugin: string,
      kind: string,
    ): Promise<Record<string, unknown[]> | null> {
      const r = await ctx.api<{ ok?: boolean; tables?: Record<string, unknown[]> }>(
        `/api/plugins/widgets/${encodeURIComponent(plugin)}/${encodeURIComponent(kind)}/tables`,
      );
      return r && r.ok && r.data && r.data.tables ? r.data.tables : null;
    }
  
    function eventMatchesSubscribes(subscribes: string[], kind: string): boolean {
      return subscribes.some(
        (pat) => pat === '*' || pat === kind || (pat.endsWith('.*') && kind.startsWith(pat.slice(0, -1))),
      );
    }
  
    async function refreshPluginFrameTables(
      frame: HTMLIFrameElement,
      cid: string,
      plugin: string,
      kind: string,
      evData: Record<string, unknown> | null = null,
    ): Promise<void> {
      if (!frame.isConnected) return;
      const tables = await fetchPluginWidgetTables(plugin, kind);
      if (tables && frame.isConnected) {
        frame.contentWindow?.postMessage(
          evData ? { type: 'widget.store', id: cid, tables, event: evData } : { type: 'widget.store', id: cid, tables },
          '*',
        );
      }
    }
  
    let pendingPluginBroadcastTimer: number | null = null;
    let pendingPluginBroadcastEvent: Record<string, unknown> | null = null;
  
    async function broadcastPluginWidgetUpdates(evData: Record<string, unknown> | null): Promise<void> {
      if (activePluginFrames.size === 0) return;
      const evKind = evData && typeof evData.kind === 'string' ? evData.kind : '';
      for (const [cid, entry] of activePluginFrames.entries()) {
        if (!entry.frame.isConnected) {
          activePluginFrames.delete(cid);
          continue;
        }
        if (entry.tables.length > 0) {
          await refreshPluginFrameTables(entry.frame, cid, entry.plugin, entry.kind, evData);
        }
        if (evKind && eventMatchesSubscribes(entry.subscribes, evKind) && entry.frame.isConnected) {
          entry.frame.contentWindow?.postMessage({ type: 'widget.event', id: cid, event: evData }, '*');
        }
      }
    }
  
    function scheduleBroadcastPluginWidgetUpdates(evData: Record<string, unknown> | null): void {
      if (activePluginFrames.size === 0) return;
      if (evData) pendingPluginBroadcastEvent = evData;
      if (pendingPluginBroadcastTimer !== null) {
        window.clearTimeout(pendingPluginBroadcastTimer);
      }
      pendingPluginBroadcastTimer = window.setTimeout(() => {
        pendingPluginBroadcastTimer = null;
        const latestEv = pendingPluginBroadcastEvent;
        pendingPluginBroadcastEvent = null;
        void broadcastPluginWidgetUpdates(latestEv);
      }, ctx.sseRefreshDebounceMs);
    }
  
    function syncPluginWidgetsAndLayouts(): void {
      const W = (window.TMUX_WIDGETS = window.TMUX_WIDGETS || {});
      const stSnap = ctx.getStoreState();
      const pluginWidgets = Array.isArray(stSnap?.plugin_widgets)
        ? stSnap.plugin_widgets
        : [];
      const disabledSet = new Set<string>(
        Array.isArray(stSnap?.disabled_plugins)
          ? stSnap.disabled_plugins.map((s: string) => String(s))
          : [],
      );
      const activeModuleUrls = new Set<string>();
      const activeIframeKinds = new Set<string>();
      const activeSpecKinds = new Set<string>();
      const activeSplitKinds = new Set<string>();
      const activeKeys = new Set<string>();
  
      for (const w of pluginWidgets) {
        if (!w || !w.kind) continue;
        activeKeys.add(`${w.plugin}:${w.kind}`);
        if (w.mode === 'module' && w.script_url) {
          activeModuleUrls.add(w.script_url);
          activeSplitKinds.add(w.kind);
          pluginAddedSplitKinds.add(w.kind);
          pluginModuleWidgetKinds.set(w.script_url, w.kind);
          ctx.ensureSplitKind(w.kind, w.title || w.kind);
          const etag = String(w.etag || '');
          const prevScript = loadedPluginScripts.get(w.script_url);
          if (!prevScript || prevScript.etag !== etag) {
            if (prevScript) prevScript.el.remove();
            const s = document.createElement('script');
            const sep = w.script_url.includes('?') ? '&' : '?';
            s.src = `${w.script_url}${sep}_pv=${++pluginWidgetLoadSeq}`;
            s.async = true;
            s.dataset.pluginWidgetScript = `${w.plugin}:${w.kind}`;
            s.onload = () => {
              if (typeof window.TMUX_RERENDER === 'function') window.TMUX_RERENDER();
            };
            loadedPluginScripts.set(w.script_url, { el: s, etag });
            document.head.appendChild(s);
          }
        } else if (w.mode === 'iframe') {
          activeIframeKinds.add(w.kind);
          activeSplitKinds.add(w.kind);
          pluginAddedSplitKinds.add(w.kind);
          ctx.ensureSplitKind(w.kind, w.title || w.kind);
          registeredPluginIframes.set(w.kind, w);
          if (typeof W[w.kind] !== 'function') {
            const wrapper: TmuxWidgetFn = async (
              body: HTMLElement,
              pane: TmuxPane,
              wCtx: TmuxWidgetContext,
            ) => {
              const desc = registeredPluginIframes.get(w.kind) || w;
              const pluginTables = Array.isArray(desc.tables) ? desc.tables : [];
              const pluginSubscribes = Array.isArray(desc.subscribes) ? desc.subscribes : [];
              const tablesPromise =
                pluginTables.length > 0 ? fetchPluginWidgetTables(desc.plugin, desc.kind) : Promise.resolve(null);
              if (desc.html_payload_url) {
                try {
                  const [r, tables] = await Promise.all([
                    ctx.api<{ html?: string; error?: string }>(desc.html_payload_url),
                    tablesPromise,
                  ]);
                  if (!r || !r.ok || !r.data) {
                    body.textContent = (r && r.data && r.data.error) || 'Failed to load plugin widget';
                    return;
                  }
                  renderSandboxedWidget(
                    body,
                    {
                      ...pane,
                      spec: {
                        ...(pane.spec || {}),
                        html: r.data.html || '',
                        pluginName: desc.plugin,
                        widgetKind: desc.kind,
                        pluginTables,
                        pluginSubscribes,
                        tables: tables || {},
                      },
                    },
                    wCtx,
                  );
                } catch (err) {
                  body.textContent =
                    (err instanceof Error ? err.message : '') || 'Failed to load plugin widget';
                }
              } else if (desc.url) {
                const tables = await tablesPromise;
                renderSandboxedWidget(
                  body,
                  {
                    ...pane,
                    spec: {
                      ...(pane.spec || {}),
                      url: desc.url,
                      pluginName: desc.plugin,
                      widgetKind: desc.kind,
                      pluginTables,
                      pluginSubscribes,
                      tables: tables || {},
                    },
                  },
                  wCtx,
                );
              }
            };
            pluginIframeWrapperKinds.add(w.kind);
            W[w.kind] = wrapper;
          }
        } else if (w.mode === 'spec') {
          activeSpecKinds.add(w.kind);
          activeSplitKinds.add(w.kind);
          pluginAddedSplitKinds.add(w.kind);
          ctx.ensureSplitKind(w.kind, w.title || w.kind);
          if (typeof W[w.kind] !== 'function') {
            pluginSpecWrapperKinds.add(w.kind);
            W[w.kind] = (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) =>
              renderViewSpecWidget(body, {...pane, spec: {...pane.spec, spec_url: w.spec_url || w.url || pane.spec?.spec_url}}, ctx);
          }
        }
      }
  
      for (const [url, entry] of loadedPluginScripts.entries()) {
        if (!activeModuleUrls.has(url)) {
          entry.el.remove();
          loadedPluginScripts.delete(url);
          const modKind = pluginModuleWidgetKinds.get(url);
          pluginModuleWidgetKinds.delete(url);
          if (modKind && !activeSplitKinds.has(modKind) && !ctx.widgetDescriptors.has(modKind)) {
            delete W[modKind];
          }
        }
      }
      for (const kind of Array.from(registeredPluginIframes.keys())) {
        if (!activeIframeKinds.has(kind)) {
          registeredPluginIframes.delete(kind);
          if (pluginIframeWrapperKinds.has(kind)) {
            pluginIframeWrapperKinds.delete(kind);
            delete W[kind];
          }
        }
      }
      for (const kind of Array.from(pluginSpecWrapperKinds)) {
        if (!activeSpecKinds.has(kind)) {
          pluginSpecWrapperKinds.delete(kind);
          if (!ctx.widgetDescriptors.has(kind)) delete W[kind];
        }
      }
      for (const kind of Array.from(pluginAddedSplitKinds)) {
        if (!activeSplitKinds.has(kind)) {
          pluginAddedSplitKinds.delete(kind);
          if (!ctx.widgetDescriptors.has(kind)) ctx.removeSplitKind(kind);
        }
      }
      const nextDisabledBuiltins = new Set<string>();
      for (const [bPlug, bKinds] of Object.entries(BUILTIN_PLUGIN_WIDGET_KINDS)) {
        if (disabledSet.has(bPlug)) {
          nextDisabledBuiltins.add(bPlug);
          for (const k of bKinds) {
            if (!activeSplitKinds.has(k)) {
              delete W[k];
              ctx.removeSplitKind(k);
            }
          }
        } else if (lastDisabledBuiltins && lastDisabledBuiltins.has(bPlug)) {
          const missing = bKinds.some((k) => typeof W[k] !== 'function');
          if (missing && ctx.getHotReload()) {
            ctx.triggerHotReload(`Plugin '${bPlug}' enabled — reloading…`);
          }
        }
      }
      lastDisabledBuiltins = nextDisabledBuiltins;
      for (const [cid, entry] of activePluginFrames.entries()) {
        if (!activeKeys.has(`${entry.plugin}:${entry.kind}`)) {
          activePluginFrames.delete(cid);
          if (entry.container && entry.container.isConnected) {
            entry.container.innerHTML = '<div class="w-muted">Plugin disabled or removed.</div>';
          }
        }
      }
      window.IMP_REFRESH_HEADER_ACTIONS?.();
    }

    const ALLOWED_SANDBOX_CMDS = new Set([
      'select-window',
      'select-pane',
      'split-window',
      'resize-pane',
      'select-layout',
      'close-popup',
    ]);
  
    function isSafeSandboxUrl(raw: unknown): boolean {
      const t = String(raw || '').trim();
      return t.startsWith('https://') || t.startsWith('http://') || (t.startsWith('/') && !t.startsWith('//'));
    }
  
    const activeViewHandles = new WeakMap<HTMLElement, { key: string; destroy: () => void }>();
  
    function renderViewSpecWidget(
      container: HTMLElement,
      pane: TmuxPane,
      _ctx: TmuxWidgetContext,
    ): void {
      if (!container) return;
      const rawSpec = (pane && pane.spec && typeof pane.spec === 'object'
        ? pane.spec
        : {}) as Record<string, unknown>;
      const inlineSpec =
        rawSpec.view_spec && typeof rawSpec.view_spec === 'object'
          ? (rawSpec.view_spec as Record<string, unknown>)
          : rawSpec.v === 1 && Array.isArray(rawSpec.atoms)
            ? rawSpec
            : null;
      const presetName = typeof rawSpec.preset === 'string' ? rawSpec.preset.trim() : '';
      const specUrl =
        typeof rawSpec.spec_url === 'string' && isSafeSandboxUrl(rawSpec.spec_url)
          ? rawSpec.spec_url.trim()
          : '';
      const tainted = Boolean(rawSpec.tainted);
      const key = `${pane.id}:${presetName}:${specUrl}:${inlineSpec ? JSON.stringify(inlineSpec) : ''}:${tainted}`;
      const prev = activeViewHandles.get(container);
      if (prev && prev.key === key) {
        container.dataset.preserveDom = pane.kind || key;
        return;
      }
      if (prev) {
        try {
          prev.destroy();
        } catch {
          // ignore teardown errors
        }
        activeViewHandles.delete(container);
      }
      container.dataset.preserveDom = pane.kind || key;
  
      const loadSpec = async (): Promise<Record<string, unknown> | null> => {
        if (inlineSpec) return inlineSpec;
        const targetUrl = presetName
          ? `/presets/${encodeURIComponent(presetName)}`
          : specUrl;
        if (!targetUrl) return null;
        const r = await ctx.api<Record<string, unknown>>(targetUrl);
        return r.ok && r.data ? r.data : null;
      };
  
      void Promise.all([
        loadSpec(),
        import('/core/view_spec.js' as string) as Promise<{
          mountViewSpec: (
            el: HTMLElement,
            opts: Record<string, unknown>,
          ) => { destroy: () => void };
        }>,
      ])
        .then(([specObj, mod]) => {
          if (!container.isConnected) return;
          if (!specObj) {
            container.textContent = 'ViewSpec not found or failed to load.';
            return;
          }
          const handle = mod.mountViewSpec(container, {
            spec: specObj,
            surfaceId: typeof rawSpec.surfaceId === 'string' ? rawSpec.surfaceId : pane.id,
            storeId: typeof rawSpec.storeId === 'string' ? rawSpec.storeId : undefined,
            tainted,
          });
          activeViewHandles.set(container, { key, destroy: () => handle.destroy() });
        })
        .catch((err: unknown) => {
          if (!container.isConnected) return;
          container.textContent =
            err instanceof Error && err.message ? err.message : 'Failed to mount ViewSpec';
        });
    }
  
    function canSandboxRead(reqBody: unknown, caps: readonly string[]): boolean {
      if (caps.includes('store.read') || caps.includes('store.read:*')) return true;
      if (reqBody === 'HeadSeq') {
        return caps.some((c) => c === 'store.read' || c.startsWith('store.read:'));
      }
      if (!reqBody || typeof reqBody !== 'object' || Array.isArray(reqBody)) return false;
      const obj = reqBody as Record<string, unknown>;
      if ('Node' in obj || 'Nodes' in obj) {
        if (caps.includes('store.read:nodes') || caps.includes('store.read:node:*')) return true;
        const nodes = obj.Nodes && typeof obj.Nodes === 'object' ? (obj.Nodes as Record<string, unknown>) : null;
        const tags =
          nodes && Array.isArray(nodes.tags)
            ? nodes.tags
                .filter((t): t is string => typeof t === 'string' && t.trim().length > 0)
                .map((t) => t.trim())
            : [];
        return tags.length > 0 && tags.every((t) => caps.includes(`store.read:node:${t}`));
      }
      if ('Edges' in obj) return caps.includes('store.read:edges');
      if ('EventsSince' in obj) return caps.includes('store.read:events');
      if ('TableGet' in obj || 'TableQuery' in obj) {
        const inner = (obj.TableGet || obj.TableQuery) as Record<string, unknown> | null;
        const tbl = inner && typeof inner.table === 'string' ? inner.table.trim() : '';
        if (!tbl) return false;
        return caps.includes(`store.read:${tbl}`) || caps.includes(`store.read:table:${tbl}`);
      }
      return false;
    }
  
    function canSandboxCommitOp(op: unknown, caps: readonly string[]): boolean {
      if (!op || typeof op !== 'object' || Array.isArray(op)) return false;
      const obj = op as Record<string, unknown>;
      if ('TablePut' in obj || 'TablePatch' in obj || 'TableDelete' in obj) {
        const inner = (obj.TablePut || obj.TablePatch || obj.TableDelete) as Record<string, unknown> | null;
        const tbl = inner && typeof inner.table === 'string' ? inner.table.trim() : '';
        if (!tbl) return false;
        if (caps.includes(`store.write:${tbl}`) || caps.includes(`store.write:table:${tbl}`)) return true;
        if ('TableDelete' in obj) {
          return caps.includes(`store.delete:${tbl}`) || caps.includes(`store.delete:table:${tbl}`);
        }
        return false;
      }
      if ('PutNode' in obj) {
        if (caps.includes('store.write:nodes') || caps.includes('store.write:node:*')) return true;
        const inner = obj.PutNode && typeof obj.PutNode === 'object' ? (obj.PutNode as Record<string, unknown>) : null;
        const tags =
          inner && Array.isArray(inner.tags)
            ? inner.tags
                .filter((t): t is string => typeof t === 'string' && t.trim().length > 0)
                .map((t) => t.trim())
            : [];
        return tags.length > 0 && tags.every((t) => caps.includes(`store.write:node:${t}`));
      }
      if ('DeleteNode' in obj) {
        return caps.includes('store.write:nodes') || caps.includes('store.delete:nodes');
      }
      if ('PutEdge' in obj || 'DeleteEdge' in obj) {
        return caps.includes('store.write:edges');
      }
      if ('EmitEvent' in obj) {
        return caps.includes('store.write:events');
      }
      return false;
    }
  
    function canSandboxCommit(ops: unknown, caps: readonly string[], tainted: boolean): boolean {
      if (tainted || !Array.isArray(ops) || ops.length === 0) return false;
      if (caps.includes('store.write') || caps.includes('store.write:*')) return true;
      return ops.every((op) => canSandboxCommitOp(op, caps));
    }
  
    function renderSandboxedWidget(container: HTMLElement, pane: TmuxPane, wCtx: TmuxWidgetContext): void {
      if (!container) return;
      const spec = (pane && pane.spec) || {};
      const html = String(spec.html || spec.sandbox_html || '');
      const moduleJs = String(spec.moduleJs || spec.module_js || '');
      const css = String(spec.css || '');
      const extUrl = spec.url && isSafeSandboxUrl(spec.url) ? String(spec.url).trim() : '';
      const pluginName = typeof spec.pluginName === 'string' ? spec.pluginName : '';
      const widgetKind = typeof spec.widgetKind === 'string' ? spec.widgetKind : '';
      const pluginTables = Array.isArray(spec.pluginTables) ? (spec.pluginTables as string[]) : [];
      const pluginSubscribes = Array.isArray(spec.pluginSubscribes)
        ? (spec.pluginSubscribes as string[])
        : [];
      const initialTables =
        spec.tables && typeof spec.tables === 'object' ? (spec.tables as Record<string, unknown[]>) : {};
      const tainted = Boolean(spec.tainted);
      const rawCaps = Array.isArray(spec.capabilities) ? spec.capabilities.map(String) : [];
      const effectiveCaps = tainted
        ? rawCaps.filter(
            (c) => c === 'store.read' || c.startsWith('store.read:') || c === 'ui.select' || c === 'ui.filter',
          )
        : rawCaps;
      const widgetKey = `${pane.id}:${extUrl || moduleJs || html}`;
      const channelId = `wf-${Math.random().toString(36).slice(2)}-${Date.now().toString(36)}`;
      let frame = container.querySelector<HTMLIFrameElement>('iframe.imp-sandbox-frame');
      if (frame && frame.dataset.widgetKey === widgetKey) {
        container.dataset.preserveDom = pane.kind || widgetKey;
        return;
      }
      container.innerHTML = '';
      container.dataset.preserveDom = pane.kind || widgetKey;
      frame = document.createElement('iframe');
      frame.className = 'imp-sandbox-frame';
      frame.setAttribute('sandbox', 'allow-scripts');
      frame.setAttribute('referrerpolicy', 'no-referrer');
      frame.src = extUrl || '/widget_frame';
      frame.dataset.widgetKey = widgetKey;
      frame.style.cssText =
        'width:100%;min-height:120px;height:180px;border:0;background:transparent;display:block;';
      const surfaceId = typeof spec.surfaceId === 'string' ? spec.surfaceId : pane.id;
      const activeFrame = frame;
      const msgTimestamps: number[] = [];
      const allowRateLimitedMsg = (): boolean => {
        const now = Date.now();
        while (msgTimestamps.length > 0 && now - msgTimestamps[0] > 1000) {
          msgTimestamps.shift();
        }
        if (msgTimestamps.length >= 30) return false;
        msgTimestamps.push(now);
        return true;
      };
      void (
        import('/core/selection_bus/index.js' as string) as Promise<{
          registerSandboxSelectionFrame?: (
            f: HTMLIFrameElement,
            cid: string,
            sid: string,
            caps: string[],
            allow: () => boolean,
          ) => void;
        }>
      )
        .then((m) =>
          m.registerSandboxSelectionFrame?.(
            activeFrame,
            channelId,
            surfaceId,
            effectiveCaps,
            allowRateLimitedMsg,
          ),
        )
        .catch(() => {});
      if (pluginName && widgetKind) {
        activePluginFrames.set(channelId, {
          frame: activeFrame,
          container,
          plugin: pluginName,
          kind: widgetKind,
          tables: pluginTables,
          subscribes: pluginSubscribes,
        });
      }
      const replyAction = (reqId: string, body: Record<string, unknown>): void => {
        if (reqId && activeFrame.isConnected) {
          activeFrame.contentWindow?.postMessage(
            { type: 'widget.action_result', id: channelId, reqId, ...body },
            '*',
          );
        }
      };
      const onMessage = (ev: MessageEvent<unknown>): void => {
        if (!activeFrame.isConnected) {
          activePluginFrames.delete(channelId);
          window.removeEventListener('message', onMessage);
          return;
        }
        if (ev.source !== activeFrame.contentWindow || ev.origin !== 'null') return;
        const msg: Record<string, unknown> | null =
          ev.data && typeof ev.data === 'object' ? (ev.data as Record<string, unknown>) : null;
        if (!msg || typeof msg !== 'object') return;
        if (msg.type === 'widget.ready') {
          activeFrame.contentWindow?.postMessage(
            {
              type: 'widget.init',
              id: channelId,
              html,
              moduleJs,
              css,
              title: (pane && pane.title) || '',
              surfaceId,
              widgetId: widgetKind || pane.kind || pane.id,
              storeId: typeof spec.storeId === 'string' ? spec.storeId : undefined,
              density: window.IMP?.theme?.getDensity?.() || 'default',
              capabilities: effectiveCaps,
              tables: initialTables,
            },
            '*',
          );
          return;
        }
        if (msg.id !== channelId) return;
        if (msg.type === 'widget.resize') {
          const h = Math.max(40, Math.min(2000, Number(msg.height) || 120));
          activeFrame.style.height = `${h}px`;
          return;
        }
        if (!allowRateLimitedMsg()) return;
        if (msg.type === 'widget.action') {
          const cmd = String(msg.cmd || '');
          const reqId = typeof msg.reqId === 'string' ? msg.reqId : '';
          const p =
            msg.payload && typeof msg.payload === 'object'
              ? (msg.payload as Record<string, unknown>)
              : {};
          if (cmd === 'confirm_one_way') {
            if (tainted) {
              replyAction(reqId, { ok: true, data: { confirmed: false }, error: 'One-way confirmation blocked on tainted surface' });
              return;
            }
            void (
              import('/sdk/components.js' as string) as Promise<{
                openConfirmGate: (cfg: Record<string, unknown>) => Promise<boolean>;
              }>
            )
              .then((mod) =>
                mod.openConfirmGate({
                  title: String(p.title || 'Confirm action'),
                  summary: String(p.summary || 'Approve this one-way action?'),
                  target: typeof p.target === 'string' ? p.target : undefined,
                  actionLabel: typeof p.actionLabel === 'string' ? p.actionLabel : 'Confirm',
                  cancelLabel: typeof p.cancelLabel === 'string' ? p.cancelLabel : 'Cancel',
                  tone: p.tone === 'bad' ? 'bad' : 'warn',
                  capabilities: Array.isArray(p.capabilities) ? p.capabilities.map(String) : undefined,
                }),
              )
              .then((confirmed) => replyAction(reqId, { ok: true, data: { confirmed } }))
              .catch(() => replyAction(reqId, { ok: true, data: { confirmed: false } }));
            return;
          }
          if (ALLOWED_SANDBOX_CMDS.has(cmd) && wCtx && typeof wCtx.runCmd === 'function') {
            const req: TmuxCmdPayload = { cmd };
            if (typeof p.target === 'string') req.target = p.target;
            if (p.dir === 'horizontal' || p.dir === 'vertical') req.dir = p.dir;
            if (typeof p.layout === 'string') req.layout = p.layout;
            if (typeof p.ratio === 'number') req.ratio = p.ratio;
            if (typeof p.zoom === 'boolean') req.zoom = p.zoom;
            void wCtx.runCmd(req).then(() => replyAction(reqId, { ok: true }));
            return;
          }
          if (pluginName && widgetKind && cmd) {
            void ctx.api<{ ok?: boolean; error?: string }>(
              `/api/plugins/widgets/${encodeURIComponent(pluginName)}/${encodeURIComponent(widgetKind)}/action`,
              { method: 'POST', body: { action: cmd, payload: p } },
            ).then(async (r) => {
              replyAction(reqId, {
                ok: Boolean(r && r.ok),
                data: r ? r.data : null,
                error: r && r.data && r.data.error ? r.data.error : r && !r.ok ? 'Action failed' : undefined,
              });
              if (pluginTables.length > 0) {
                await refreshPluginFrameTables(activeFrame, channelId, pluginName, widgetKind);
              }
            });
          } else {
            replyAction(reqId, { ok: false, error: 'Unsupported widget action' });
          }
          return;
        }
        if (msg.type === 'widget.call_tool') {
          const reqId = typeof msg.reqId === 'string' ? msg.reqId : '';
          const door = msg.door === 'two-way' ? 'two-way' : 'one-way';
          void (
            import('/core/selection_bus/index.js' as string) as Promise<{
              handleSandboxCallTool?: (cfg: unknown) => Promise<void>;
            }>
          )
            .then((m) => {
              if (!m.handleSandboxCallTool) throw new Error('Tool bridge unavailable');
              return m.handleSandboxCallTool({
                surfaceId,
                effectiveCaps,
                tainted,
                pluginName,
                widgetKind,
                allowedCmds: ALLOWED_SANDBOX_CMDS,
                runCmd: wCtx?.runCmd,
                api: ctx.api,
                msg,
                replyAction,
              });
            })
            .catch((err: unknown) =>
              replyAction(reqId, {
                ok: false,
                door,
                error: err instanceof Error ? err.message : 'Tool call failed',
              }),
            );
          return;
        }
        if (msg.type === 'widget.store_rpc') {
          const action = String(msg.action || '');
          const reqId = typeof msg.reqId === 'string' ? msg.reqId : '';
          const params =
            msg.params && typeof msg.params === 'object'
              ? (msg.params as Record<string, unknown>)
              : {};
          if (pluginName && widgetKind && action) {
            void ctx.api<{ ok?: boolean; data?: unknown; error?: string }>(
              `/api/plugins/widgets/${encodeURIComponent(pluginName)}/${encodeURIComponent(widgetKind)}/store`,
              { method: 'POST', body: { ...params, action } },
            ).then(async (r) => {
              replyAction(reqId, {
                ok: Boolean(r && r.ok),
                data: r && r.data ? r.data.data : null,
                error: r && r.data && r.data.error ? r.data.error : r && !r.ok ? 'Store RPC failed' : undefined,
              });
              if (r && r.ok && ['put', 'patch', 'delete'].includes(action) && pluginTables.length > 0) {
                await refreshPluginFrameTables(activeFrame, channelId, pluginName, widgetKind);
              }
            });
          } else if (action === 'read') {
            const storeParam = typeof params.store === 'string' ? params.store : '';
            const reqBody = params.req !== undefined ? params.req : params;
            if (!canSandboxRead(reqBody, effectiveCaps)) {
              replyAction(reqId, { ok: false, error: 'Store read denied: missing matching store.read capability' });
              return;
            }
            const url = storeParam
              ? `/api/read?store=${encodeURIComponent(storeParam)}`
              : '/api/read';
            void ctx.api<unknown>(url, { method: 'POST', body: reqBody }).then((r) => {
              replyAction(reqId, {
                ok: Boolean(r && r.ok),
                data: r ? r.data : null,
                error: r && !r.ok ? 'Store read failed' : undefined,
              });
            });
          } else if (action === 'commit') {
            const ops = Array.isArray(params.ops) ? params.ops : [];
            if (!canSandboxCommit(ops, effectiveCaps, tainted)) {
              replyAction(reqId, {
                ok: false,
                error: tainted
                  ? 'Store write blocked: tainted surface is read-only'
                  : 'Store write denied: missing matching store.write capability for op target',
              });
              return;
            }
            const storeParam = typeof params.store === 'string' ? params.store : '';
            const url = storeParam
              ? `/api/commit?store=${encodeURIComponent(storeParam)}`
              : '/api/commit';
            void ctx.api<unknown>(url, {
              method: 'POST',
              body: {
                preconditions: Array.isArray(params.preconditions) ? params.preconditions : [],
                ops,
              },
            }).then((r) => {
              replyAction(reqId, {
                ok: Boolean(r && r.ok),
                data: r ? r.data : null,
                error: r && !r.ok ? 'Store commit failed' : undefined,
              });
            });
          } else {
            replyAction(reqId, { ok: false, error: 'Store RPC not configured for widget' });
          }
          return;
        }
        if (msg.type === 'widget.emit' && wCtx && typeof wCtx.emit === 'function') {
          const kind = String(msg.kind || '');
          if (!kind.startsWith('widget.')) return;
          void wCtx.emit(
            kind,
            msg.payload && typeof msg.payload === 'object'
              ? (msg.payload as Record<string, unknown>)
              : {},
          );
        }
      };
      window.addEventListener('message', onMessage);
      container.appendChild(activeFrame);
    }

    window.IMP_RENDER_SANDBOXED_WIDGET = renderSandboxedWidget;
    W['html-widget'] = renderSandboxedWidget;
    W['sandbox-widget'] = renderSandboxedWidget;
    W['view'] = renderViewSpecWidget;
    W['view-spec'] = renderViewSpecWidget;

    return {
      syncPluginWidgetsAndLayouts,
      scheduleBroadcastPluginWidgetUpdates,
      renderViewSpecWidget,
      renderSandboxedWidget,
    };
  };
})();
