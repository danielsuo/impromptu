import { createButton } from '@imp/components';
import type { KeyedSlotSpec, SettingsHostAdapter } from './types';

export function shortenHomePath(raw: string): string {
  return String(raw || '')
    .replace(/\/(?:usr\/local\/google\/)?home\/[^/\s,)]+/g, '~')
    .replace(/\/Users\/[^/\s,)]+/g, '~');
}

export function fileNameFromPath(raw?: string | null): string {
  const s = String(raw || '').trim();
  if (!s) return '';
  const parts = s.split('/');
  return parts[parts.length - 1] || s;
}

export function isPlainObject(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function tomlScalar(v: unknown): string {
  if (typeof v === 'string') return JSON.stringify(v);
  if (typeof v === 'number' || typeof v === 'boolean') return String(v);
  if (Array.isArray(v)) return `[${v.map((x) => tomlScalar(x)).join(', ')}]`;
  return JSON.stringify(v);
}

export function renderTomlFromObject(obj: Record<string, unknown>): string {
  const lines: string[] = [];
  const emitTable = (prefix: string, tbl: Record<string, unknown>): void => {
    const scalars: Array<[string, unknown]> = [];
    const tables: Array<[string, Record<string, unknown>]> = [];
    const tableArrays: Array<[string, Array<Record<string, unknown>>]> = [];
    for (const [k, v] of Object.entries(tbl)) {
      if (v === undefined || v === null) continue;
      if (Array.isArray(v) && v.length > 0 && v.every((x) => isPlainObject(x))) {
        tableArrays.push([k, v as Array<Record<string, unknown>>]);
      } else if (isPlainObject(v)) {
        tables.push([k, v]);
      } else {
        scalars.push([k, v]);
      }
    }
    if (prefix && scalars.length > 0) lines.push(`[${prefix}]`);
    for (const [k, v] of scalars) {
      const key = /^[A-Za-z0-9_-]+$/.test(k) ? k : JSON.stringify(k);
      lines.push(`${key} = ${tomlScalar(v)}`);
    }
    if (scalars.length > 0) lines.push('');
    for (const [k, sub] of tables) {
      const key = /^[A-Za-z0-9_-]+$/.test(k) ? k : JSON.stringify(k);
      emitTable(prefix ? `${prefix}.${key}` : key, sub);
    }
    for (const [k, arr] of tableArrays) {
      const key = /^[A-Za-z0-9_-]+$/.test(k) ? k : JSON.stringify(k);
      const full = prefix ? `${prefix}.${key}` : key;
      for (const item of arr) {
        lines.push(`[[${full}]]`);
        emitTable('', item);
      }
    }
  };
  emitTable('', obj);
  return `${lines.join('\n').trim()}\n`;
}

export function humanizeSettingsError(
  status: number,
  serverErr: string | undefined,
  action: string,
): string {
  const base = (serverErr || '').trim();
  if (status === 403) {
    return `${action} permission denied (403). Check UI write permissions or auth token, then retry.${base ? ` (${base})` : ''}`;
  }
  if (status === 404) {
    return `${action} target not found (404). Reload Settings and verify the file or resource still exists.${base ? ` (${base})` : ''}`;
  }
  if (status === 409) {
    return `${action} conflict (409): configuration changed on disk or is locked by another process. Click Reload to fetch the latest version.${base ? ` (${base})` : ''}`;
  }
  return base || `${action} failed (HTTP ${status})`;
}

export function pluralSettings(n: number, singular: string, pluralForm = `${singular}s`): string {
  return `${n} ${n === 1 ? singular : pluralForm}`;
}

export function cloneJson<T>(v: T): T {
  return JSON.parse(JSON.stringify(v)) as T;
}

export function formatUptime(startedAtMs: number | null | undefined): string {
  if (!startedAtMs || startedAtMs <= 0) return '';
  const totalSec = Math.max(0, Math.floor((Date.now() - startedAtMs) / 1000));
  const hrs = Math.floor(totalSec / 3600);
  const mins = Math.floor((totalSec % 3600) / 60);
  const secs = totalSec % 60;
  if (hrs > 0) return `${hrs}h ${String(mins).padStart(2, '0')}m`;
  if (mins > 0) return `${mins}m ${String(secs).padStart(2, '0')}s`;
  return `${secs}s`;
}

export function reconcileKeyed<T extends HTMLElement>(parent: HTMLElement, specs: Array<KeyedSlotSpec<T>>): void {
  const existing = new Map<string, T>();
  for (const child of Array.from(parent.children)) {
    if (!(child instanceof HTMLElement)) {
      child.remove();
      continue;
    }
    const k = child.dataset.rkey;
    if (k && !existing.has(k)) existing.set(k, child as T);
    else child.remove();
  }
  const keep = new Set(specs.map((s) => s.key));
  for (const [k, node] of existing.entries()) {
    if (!keep.has(k)) {
      node.remove();
      existing.delete(k);
    }
  }
  specs.forEach((spec, idx) => {
    let node = existing.get(spec.key);
    if (!node) {
      node = spec.create();
      node.dataset.rkey = spec.key;
    }
    spec.update(node);
    const curAtIdx = parent.children[idx] || null;
    if (curAtIdx !== node) parent.insertBefore(node, curAtIdx);
  });
}

export function mkSettingsBtn(
  _host: SettingsHostAdapter,
  label: string,
  attrs: Record<string, string | null | undefined>,
  onClick: (e: MouseEvent) => void,
): HTMLElement {
  const cls = attrs.class || '';
  const isPrimary = cls.includes('active');
  const isDanger = cls.includes('danger');
  const el = createButton({
    label,
    variant: isPrimary ? 'filled' : isDanger ? 'danger' : 'outlined',
    size: 'sm',
    className: cls || undefined,
    disabled: Boolean(attrs.disabled),
    onClick: (e: MouseEvent) => onClick(e),
  });
  const target = el.querySelector('button') || el;
  for (const [k, v] of Object.entries(attrs)) {
    if (k === 'class' || k === 'disabled' || k === 'title' || v == null) continue;
    target.setAttribute(k, v);
  }
  if (attrs.title) target.setAttribute('title', attrs.title);
  return el;
}

export function syncBtnStyle(btnHost: HTMLElement, label: string, active: boolean, disabled = false): void {
  const inner = (btnHost.querySelector('button') || btnHost) as HTMLButtonElement;
  const lbl = inner.querySelector<HTMLElement>('.imp-btn-label');
  if (lbl) {
    if (lbl.textContent !== label) lbl.textContent = label;
  } else if (inner.textContent !== label) {
    inner.textContent = label;
  }
  inner.classList.toggle('active', active);
  inner.classList.toggle('imp-btn-filled', active);
  inner.classList.toggle('imp-btn-outlined', !active);
  inner.disabled = disabled;
}
