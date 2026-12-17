/** Runtime update, upgrade/restart control, hard refresh, and typing-safe hot reload. */
interface RuntimeUpdatesHandle {
  waitForServerReady?: (maxWaitMs?: number) => Promise<boolean>;
}

(() => {
  window.IMP_INIT_UPDATES = (ctx: RuntimeUpdatesCtx): RuntimeUpdatesHandle => {
    let hardRefreshing = false;
    let pendingUpgradeReload = false;
    let notifiedUpdateKey: string | null = null;
    let upgradeBusy = false;
    let upgradeLogs: string[] = [];
    let logsAreServerSnapshot = false;
    let reloadScheduled = false;
    let pendingFrontendReload: { reason: string; key: string } | null = null;
    let readyzInFlight: Promise<boolean> | null = null;

    async function probeReadyzOnce(): Promise<boolean> {
      const ac = typeof AbortController === 'function' ? new AbortController() : null;
      const tid = ac ? window.setTimeout(() => ac.abort(), 2000) : null;
      try {
        const r = await fetch('/readyz', {
          cache: 'no-store',
          credentials: 'same-origin',
          ...(ac ? { signal: ac.signal } : {}),
        });
        // Only 5xx (e.g. 502/503/504 during restart) and network errors mean unavailable;
        // 4xx (such as 401/403 re-auth or 404 on minimal servers) should proceed.
        return r.status < 500;
      } catch {
        return false;
      } finally {
        if (tid !== null) window.clearTimeout(tid);
      }
    }

    function waitForServerReady(maxWaitMs = 10_000): Promise<boolean> {
      if (readyzInFlight) return readyzInFlight;
      const p = (async (): Promise<boolean> => {
        const deadline = Date.now() + Math.max(0, maxWaitMs);
        let delayMs = 200;
        while (true) {
          if (await probeReadyzOnce()) return true;
          const rem = deadline - Date.now();
          if (rem <= 0) return false;
          await new Promise<void>((r) => window.setTimeout(r, Math.min(delayMs, rem)));
          delayMs = Math.min(1500, delayMs * 2);
        }
      })().finally(() => {
        if (readyzInFlight === p) readyzInFlight = null;
      });
      readyzInFlight = p;
      return p;
    }

    function syncFromServerStatus(st?: UpdateStatus | null): void {
      if (!st) return;
      const serverBusy = st.status === 'updating' || st.status === 'restarting';
      if (
        serverBusy &&
        Array.isArray(st.logs) &&
        st.logs.length > 0 &&
        (upgradeLogs.length === 0 || logsAreServerSnapshot)
      ) {
        upgradeLogs = st.logs.slice(-100);
        logsAreServerSnapshot = true;
      } else if (!serverBusy && !upgradeBusy && logsAreServerSnapshot) {
        upgradeLogs = [];
        logsAreServerSnapshot = false;
      }
    }

    function pushUpgradeLog(line: string): void {
      const clean = String(line || '').trimEnd();
      if (!clean) return;
      logsAreServerSnapshot = false;
      if (upgradeLogs.length >= 120) upgradeLogs = upgradeLogs.slice(-99);
      upgradeLogs.push(clean);
      window.dispatchEvent(new CustomEvent('imp-upgrade-log', { detail: { line: clean } }));
    }

    function readMetaUiVersion(): string {
      try {
        return (
          document.querySelector('meta[name="store-ui-version"]')?.getAttribute('content')?.trim() ||
          ''
        );
      } catch {
        return '';
      }
    }

    function renderUpdatePill(): void {
      window.IMP_REFRESH_HEADER_ACTIONS?.();
    }

    function formatReloadKey(uiVer?: string | null, bootId?: string | null): string | undefined {
      const uv = uiVer || ctx.getInitialUiVersion() || '';
      const bi = bootId || '';
      return uv && bi ? `${uv}:${bi}` : uv || bi || undefined;
    }

    async function hardRefreshApp(): Promise<void> {
      if (hardRefreshing) return;
      hardRefreshing = true;
      const btn = document.getElementById('hardRefreshBtn') as HTMLButtonElement | null;
      const origLabel = btn?.getAttribute('aria-label') || 'Hard Refresh';
      const origTitle = btn?.title || 'Hard Refresh (clear cache & reload)';
      let unloaded = false;
      const resetHardRefresh = (): void => {
        hardRefreshing = false;
        reloadScheduled = false;
        if (btn) {
          btn.disabled = false;
          btn.classList.remove('is-spinning');
          btn.removeAttribute('aria-busy');
          btn.setAttribute('aria-label', origLabel);
          btn.title = origTitle;
        }
        ctx.connectStoreEvents();
      };
      if (btn) {
        btn.disabled = true;
        btn.setAttribute('aria-busy', 'true');
        btn.setAttribute('aria-label', 'Hard Refresh: Clearing caches');
        btn.title = 'Clearing caches...';
        btn.classList.add('is-spinning');
      }
      try {
        const cacheWork =
          'caches' in window
            ? caches.keys().then((ks) => Promise.all(ks.map((k) => caches.delete(k)))).catch(() => {})
            : Promise.resolve();
        const swWork =
          'serviceWorker' in navigator
            ? navigator.serviceWorker.getRegistrations()
                .then((rs) =>
                  Promise.all(
                    rs.map(async (r) => {
                      try {
                        await r.update();
                      } catch {
                        // Ignore update errors during unregister.
                      }
                      try {
                        await r.unregister();
                      } catch {
                        // Ignore unregister errors.
                      }
                    }),
                  ),
                )
                .catch(() => {})
            : Promise.resolve();
        const readyPromise = waitForServerReady(10_000);
        await Promise.race([
          Promise.all([cacheWork, swWork]),
          new Promise<void>((r) => setTimeout(r, 1200)),
        ]);
        if (!(await readyPromise)) {
          ctx.toast('Server is still restarting — will reload when ready.', 'info', 4000);
          resetHardRefresh();
          return;
        }
        if (btn) {
          btn.setAttribute('aria-label', 'Hard Refresh: Reloading');
          btn.title = 'Reloading...';
        }
        const urls = [window.location.pathname || '/'];
        document.querySelectorAll<HTMLScriptElement>('script[src]').forEach((s) => {
          try {
            const u = new URL(s.src, window.location.href);
            if (u.origin === window.location.origin) {
              urls.push(u.pathname + u.search);
            }
          } catch {
            // Ignore invalid script src.
          }
        });
        try {
          await Promise.race([
            Promise.all(
              urls.map((u) => fetch(u, { cache: 'reload', credentials: 'include' }).catch(() => {})),
            ),
            new Promise<void>((r) => setTimeout(r, 1200)),
          ]);
        } catch {
          // Ignore network errors before reload.
        }
        ctx.closeStoreEvents();
        ctx.clearWarmStateCache();
        pendingFrontendReload = null;
        pendingUpgradeReload = false;
        const nextUrl = new URL(window.location.href);
        const prevR = nextUrl.searchParams.get('_r');
        let nextR = String(Date.now());
        if (prevR === nextR) nextR = String(Number(nextR) + 1);
        nextUrl.searchParams.set('_r', nextR);
        await new Promise<void>((resolve) => {
          let timerId: number | null = null;
          const done = (): void => {
            window.removeEventListener('pagehide', onHide);
            if (timerId !== null) {
              window.clearTimeout(timerId);
              timerId = null;
            }
            resolve();
          };
          const onHide = (): void => {
            unloaded = true;
            done();
          };
          window.addEventListener('pagehide', onHide, { once: true });
          timerId = window.setTimeout(done, 1500);
          window.location.replace(nextUrl.toString());
        });
        if (!unloaded) resetHardRefresh();
      } catch {
        if (!unloaded) resetHardRefresh();
      }
    }
    window.TMUX_HARD_REFRESH = hardRefreshApp;
  
    async function checkForUpdates(): Promise<UpdateStatus | null> {
      const res = await ctx.api<{ ok?: boolean; update_status?: UpdateStatus; error?: string }>(
        '/api/update/check',
        { method: 'POST', body: {}, timeoutMs: 25_000, skipStateRefresh: true },
      );
      if (!res || !res.ok) {
        const err = (res && res.data && res.data.error) || 'Update check failed';
        ctx.toast(err, 'err', 4000);
        return null;
      }
      const next = res.data?.update_status || null;
      if (next) {
        ctx.getStoreState().update_status = next;
        syncFromServerStatus(next);
        renderUpdatePill();
        window.dispatchEvent(new CustomEvent('imp-update-status', { detail: next }));
        if (next.available) {
          ctx.toast(
            next.summary
              ? `Update available (${next.latest || next.channel}): ${next.summary}`
              : `Update available: ${next.latest || next.channel || 'new'}`,
            'info',
            4000,
          );
        } else {
          ctx.toast(`Up to date${next.current ? ` (${next.current})` : ''}.`, 'ok', 2800);
        }
      }
      return next;
    }
  
    async function runServerControlAction(
      path: '/api/upgrade' | '/api/restart',
      actionLabel: string,
    ): Promise<{ ok: boolean; restarting?: boolean; error?: string; logs?: string[] }> {
      if (upgradeBusy) {
        return { ok: false, error: `${actionLabel} already in progress` };
      }
      upgradeBusy = true;
      upgradeLogs = [];
      logsAreServerSnapshot = false;
      renderUpdatePill();
      window.dispatchEvent(
        new CustomEvent('imp-update-status', { detail: ctx.getStoreState().update_status || null }),
      );
      try {
        const res = await ctx.api<{
          ok?: boolean;
          restarting?: boolean;
          error?: string;
          logs?: string[];
          update_status?: UpdateStatus;
        }>(path, {
          method: 'POST',
          body: {},
          timeoutMs: path === '/api/upgrade' ? 120_000 : 20_000,
          skipStateRefresh: true,
        });
        if (!res || !res.ok) {
          upgradeBusy = false;
          renderUpdatePill();
          window.dispatchEvent(
            new CustomEvent('imp-update-status', { detail: ctx.getStoreState().update_status || null }),
          );
          const err = (res && res.data && res.data.error) || `${actionLabel} failed`;
          pushUpgradeLog(`Error: ${err}`);
          ctx.toast(err, 'err', 6000);
          return { ok: false, error: err, logs: res?.data?.logs };
        }
        const d = res.data || {};
        if (Array.isArray(d.logs)) {
          for (const l of d.logs) {
            if (!upgradeLogs.includes(l)) pushUpgradeLog(l);
          }
        }
        if (d.restarting) {
          pendingUpgradeReload = true;
          ctx.toast(`${actionLabel} — restarting UI server...`, 'info', 4500);
          return { ok: true, restarting: true, logs: d.logs };
        }
        upgradeBusy = false;
        if (d.update_status) {
          ctx.getStoreState().update_status = d.update_status;
        } else {
          await ctx.refreshStoreState();
        }
        renderUpdatePill();
        window.dispatchEvent(
          new CustomEvent('imp-update-status', { detail: ctx.getStoreState().update_status || null }),
        );
        ctx.toast(`${actionLabel} complete.`, 'ok', 3000);
        return { ok: true, restarting: false, logs: d.logs };
      } catch (err) {
        upgradeBusy = false;
        renderUpdatePill();
        window.dispatchEvent(
          new CustomEvent('imp-update-status', { detail: ctx.getStoreState().update_status || null }),
        );
        const msg = (err instanceof Error ? err.message : '') || `${actionLabel} failed`;
        pushUpgradeLog(`Error: ${msg}`);
        ctx.toast(msg, 'err', 6000);
        return { ok: false, error: msg };
      }
    }
  
    async function applyUpgrade(): Promise<{
      ok: boolean;
      restarting?: boolean;
      error?: string;
      logs?: string[];
    }> {
      return runServerControlAction('/api/upgrade', 'Update & Hot Restart');
    }
  
    async function restartServer(): Promise<{
      ok: boolean;
      restarting?: boolean;
      error?: string;
      logs?: string[];
    }> {
      return runServerControlAction('/api/restart', 'Hot Restart UI Server');
    }
  
    async function hotReloadFrontend(): Promise<void> {
      await hardRefreshApp();
    }
  
    async function clickUpdatePill(): Promise<void> {
      if (typeof window.IMP_OPEN_UPDATE_DIALOG === 'function') {
        window.IMP_OPEN_UPDATE_DIALOG({ mode: 'inspect' });
        return;
      }
      const u = ctx.getStoreState() && ctx.getStoreState().update_status;
      if (!u) return;
      const canApply = Boolean(ctx.getStoreState().upgrade_enabled && u.can_apply);
      if (!canApply) {
        ctx.toast(
          u.summary
            ? `Update available (${u.latest || u.channel}): ${u.summary}`
            : `Update available${u.latest ? ` ${u.latest}` : ''}`,
          'info',
          5000,
        );
        return;
      }
      await applyUpgrade();
    }
  

    function isTypingInTextInput(): boolean {
      const el = document.activeElement;
      if (!el || !(el instanceof HTMLElement)) return false;
      if (el.isContentEditable) return (el.textContent || '').trim().length > 0;
      if (el.tagName === 'TEXTAREA') {
        return ((el as HTMLTextAreaElement).value || '').length > 0;
      }
      if (el.tagName === 'INPUT') {
        const inp = el as HTMLInputElement;
        const ty = (inp.type || 'text').toLowerCase();
        if (['button', 'submit', 'reset', 'checkbox', 'radio', 'file', 'hidden'].includes(ty)) {
          return false;
        }
        return (inp.value || '').length > 0;
      }
      return false;
    }
  
    function triggerHotReload(msg: string, reloadKey?: string): void {
      const key = reloadKey || ctx.getInitialUiVersion() || String(Date.now());
      if (reloadScheduled) {
        if (pendingFrontendReload && pendingFrontendReload.key !== key) {
          pendingFrontendReload = { reason: msg, key };
          renderUpdatePill();
        }
        return;
      }
      reloadScheduled = true;
      const activeEl = document.activeElement;
      if (activeEl instanceof HTMLElement && isTypingInTextInput()) {
        pendingFrontendReload = { reason: msg, key };
        renderUpdatePill();
        ctx.toast('Update ready — reloading when input finishes...', 'info', 2500);
        let fired = false;
        const cleanup = (): void => {
          activeEl.removeEventListener('blur', onBlur);
          activeEl.removeEventListener('input', onInput);
          activeEl.removeEventListener('change', onInput);
        };
        const flush = (): void => {
          if (fired) return;
          fired = true;
          cleanup();
          setTimeout(() => {
            void hardRefreshApp();
          }, 100);
        };
        const onBlur = (ev: FocusEvent): void => {
          if (
            ev.relatedTarget instanceof HTMLElement &&
            ev.relatedTarget.closest('.w-update-pill-dismiss')
          ) {
            return;
          }
          flush();
        };
        const onInput = (): void => {
          if (document.activeElement !== activeEl || !isTypingInTextInput()) {
            flush();
          }
        };
        activeEl.addEventListener('blur', onBlur);
        activeEl.addEventListener('input', onInput);
        activeEl.addEventListener('change', onInput);
        return;
      }
      pendingFrontendReload = null;
      ctx.toast(msg, 'info', 1500);
      setTimeout(() => {
        void hardRefreshApp();
      }, 100);
    }

    window.TMUX_HARD_REFRESH = hardRefreshApp;

    return {
      pushUpgradeLog,
      hardRefreshApp,
      checkForUpdates,
      applyUpgrade,
      restartServer,
      hotReloadFrontend,
      clickUpdatePill,
      renderUpdatePill,
      readMetaUiVersion,
      formatReloadKey,
      triggerHotReload,
      waitForServerReady,
      isReloadBusy: () => reloadScheduled || hardRefreshing,
      getUpgradeBusy: () => upgradeBusy,
      setUpgradeBusy: (v: boolean) => { upgradeBusy = v; },
      getUpgradeLogs: () => upgradeLogs.slice(),
      syncFromServerStatus,
      getPendingUpgradeReload: () => pendingUpgradeReload,
      setPendingUpgradeReload: (v: boolean) => { pendingUpgradeReload = v; },
      getPendingFrontendReload: () => pendingFrontendReload,
      getNotifiedUpdateKey: () => notifiedUpdateKey,
      setNotifiedUpdateKey: (v: string | null) => { notifiedUpdateKey = v; },
    };
  };
})();
