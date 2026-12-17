import { createField } from '@imp/components';
import { isPlainObject, reconcileKeyed } from './toml';
import type {
  ConfigFieldSchema,
  ConfigResponse,
  ConfigSectionSchema,
  FieldSlotState,
  SectionTreeNode,
} from './types';

function isCompactArrayValue(val: unknown, schema?: ConfigFieldSchema): boolean {
  if (Array.isArray(val)) {
    return (
      val.length === 0 ||
      (val.every((x) => typeof x === 'string' || typeof x === 'number' || typeof x === 'boolean') &&
        JSON.stringify(val).length <= 80)
    );
  }
  return schema?.type === 'array' && (val === null || val === undefined);
}

export function inferFieldType(val: unknown, schema?: ConfigFieldSchema): string {
  if (typeof val === 'boolean') return 'boolean';
  if (typeof val === 'number') return 'number';
  if (typeof val === 'string') return 'string';
  if (isCompactArrayValue(val, schema)) return 'compact_array';
  if (Array.isArray(val) || isPlainObject(val)) return 'json';
  if (schema?.type === 'boolean') return 'boolean';
  if (schema?.type === 'number') return 'number';
  if (schema?.type === 'array' || schema?.type === 'object') return 'json';
  return 'string';
}

function renderConfigField(
  sectionName: string,
  key: string,
  val: unknown,
  onUpdate: (next: unknown) => void,
  markDirty: () => void,
  getLoaded: () => ConfigResponse | null,
  schema?: ConfigFieldSchema,
): ImpFieldElement {
  const fieldId = `${sectionName}.${key}`;
  const ftype = inferFieldType(val, schema);
  const isFullWidth = key === 'path' || key.endsWith('_path');
  const baseLabel = schema?.restart_required ? `${key} *` : key;
  const hint = schema?.description || '';

  if (ftype === 'boolean') {
    const field = createField({
      label: baseLabel,
      type: 'checkbox',
      checked: val === true,
      hint,
      onChange: () => {
        const ctrl = field.controlEl as HTMLInputElement | null;
        const next = Boolean(ctrl?.checked);
        onUpdate(next);
        markDirty();
      },
    });
    field.controlEl?.setAttribute('data-config-field', fieldId);
    return field;
  }

  if (ftype === 'number') {
    const field = createField({
      label: baseLabel,
      type: 'number',
      value: typeof val === 'number' ? String(val) : '',
      placeholder: schema?.nullable ? '(unset)' : '',
      hint,
      onInput: (rawStr: string) => {
        const raw = rawStr.trim();
        if (raw === '' && schema?.nullable) {
          field.setError('');
          onUpdate(null);
          markDirty();
          return;
        }
        const parsed = Number(raw);
        if (!Number.isNaN(parsed) && raw !== '') {
          field.setError('');
          onUpdate(parsed);
          markDirty();
        } else {
          field.setError(`Expected a valid number for ${fieldId}`);
        }
      },
    });
    field.controlEl?.setAttribute('data-config-field', fieldId);
    field.controlEl?.classList.add('imp-num');
    return field;
  }

  if (ftype === 'string') {
    const strVal = typeof val === 'string' ? val : '';
    const redacted = strVal === '[REDACTED]';
    const loaded = getLoaded();
    const authRuntimeHint =
      fieldId === 'ui.auth_token' && !strVal && loaded?.runtime_summary?.auth_configured === true
        ? '(configured via CLI/env; unset in file)'
        : schema?.nullable
          ? '(unset)'
          : '';
    const field = createField({
      label: baseLabel,
      type: 'text',
      value: strVal,
      placeholder: redacted ? '[REDACTED] (leave unchanged to keep secret)' : authRuntimeHint,
      hint,
      onInput: (next: string) => {
        if (next === '' && schema?.nullable) onUpdate(schema?.secret ? undefined : null);
        else onUpdate(next);
        markDirty();
      },
    });
    if (isFullWidth) field.classList.add('is-full');
    field.controlEl?.setAttribute('data-config-field', fieldId);
    return field;
  }

  if (ftype === 'compact_array') {
    const arrText = Array.isArray(val) ? JSON.stringify(val) : '[]';
    const applyCompactArray = (rawStr: string, commit: boolean): void => {
      const raw = rawStr.trim();
      if (raw === '') {
        field.setError('');
        onUpdate([]);
        markDirty();
        return;
      }
      if (raw.startsWith('[')) {
        try {
          const parsed = JSON.parse(raw) as unknown;
          if (!Array.isArray(parsed)) {
            if (commit) field.setError(`Expected a JSON array for ${fieldId}`);
            return;
          }
          field.setError('');
          onUpdate(parsed);
          markDirty();
        } catch (err) {
          if (commit) field.setError(`Invalid JSON in ${fieldId}: ${String(err)}`);
        }
        return;
      }
      field.setError('');
      onUpdate(raw.split(',').map((s) => s.trim()).filter(Boolean));
      markDirty();
    };
    const field = createField({
      label: baseLabel,
      type: 'text',
      value: arrText,
      placeholder: '[]',
      hint,
      onInput: (rawStr: string) => applyCompactArray(rawStr, false),
      onChange: (rawStr: string) => applyCompactArray(rawStr, true),
    });
    field.controlEl?.setAttribute('data-config-field', fieldId);
    field.controlEl?.setAttribute('spellcheck', 'false');
    return field;
  }

  const field = createField({
    label: baseLabel,
    type: 'textarea',
    rows: 3,
    value: val === null || val === undefined ? '' : JSON.stringify(val, null, 2),
    placeholder: val === null || val === undefined ? '(unset — enter JSON)' : '',
    hint,
    onChange: (rawStr: string) => {
      const raw = rawStr.trim();
      if (raw === '' && schema?.nullable) {
        field.setError('');
        onUpdate(null);
        markDirty();
        return;
      }
      try {
        onUpdate(JSON.parse(raw));
        field.setError('');
        markDirty();
      } catch (err) {
        field.setError(`Invalid JSON in ${fieldId}: ${String(err)}`);
      }
    },
  });
  field.classList.add('is-json');
  field.controlEl?.setAttribute('data-config-field', fieldId);
  field.controlEl?.setAttribute('spellcheck', 'false');
  return field;
}

const fieldSlotMap = new WeakMap<ImpFieldElement, FieldSlotState>();

function buildConfigField(
  sectionName: string,
  key: string,
  val: unknown,
  onUpdate: (next: unknown) => void,
  markDirty: () => void,
  getLoaded: () => ConfigResponse | null,
  schema?: ConfigFieldSchema,
): ImpFieldElement {
  const state: FieldSlotState = {
    ftype: inferFieldType(val, schema),
    baseLabel: schema?.restart_required ? `${key} *` : key,
    onUpdate,
  };
  const field = renderConfigField(
    sectionName,
    key,
    val,
    (next) => state.onUpdate(next),
    markDirty,
    getLoaded,
    schema,
  );
  fieldSlotMap.set(field, state);
  return field;
}

function syncConfigField(
  field: ImpFieldElement,
  key: string,
  val: unknown,
  onUpdate: (next: unknown) => void,
  forceFieldSync: boolean,
  schema?: ConfigFieldSchema,
): void {
  const state = fieldSlotMap.get(field);
  if (!state) return;
  state.onUpdate = onUpdate;
  state.baseLabel = schema?.restart_required ? `${key} *` : key;
  const ctrl = field.controlEl;
  if (ctrl && document.activeElement === ctrl && !forceFieldSync) return;
  if (state.ftype === 'boolean') {
    const chk = ctrl as HTMLInputElement | null;
    const checked = val === true;
    if (chk && chk.checked !== checked) chk.checked = checked;
    const lblEl = field.querySelector<HTMLLabelElement>('.imp-field-label');
    if (lblEl && lblEl.textContent !== state.baseLabel) lblEl.textContent = state.baseLabel;
  } else if (state.ftype === 'number') {
    const inp = ctrl as HTMLInputElement | null;
    const nextStr = typeof val === 'number' ? String(val) : '';
    if (inp && inp.value !== nextStr) inp.value = nextStr;
  } else if (state.ftype === 'string') {
    const inp = ctrl as HTMLInputElement | null;
    const nextStr = typeof val === 'string' ? val : '';
    if (inp && inp.value !== nextStr) inp.value = nextStr;
  } else if (state.ftype === 'compact_array') {
    const inp = ctrl as HTMLInputElement | null;
    const nextStr = Array.isArray(val) ? JSON.stringify(val) : '[]';
    if (inp && inp.value !== nextStr) inp.value = nextStr;
  } else {
    const ta = ctrl as HTMLTextAreaElement | null;
    const nextStr = val === null || val === undefined ? '' : JSON.stringify(val, null, 2);
    if (ta && ta.value !== nextStr) ta.value = nextStr;
  }
}

export function reconcileFieldGrid(
  grid: HTMLElement,
  sectionName: string,
  entries: Array<{ key: string; val: unknown; schema?: ConfigFieldSchema; onUpdate: (next: unknown) => void }>,
  markDirty: () => void,
  getLoaded: () => ConfigResponse | null,
  forceFieldSync: boolean,
): void {
  reconcileKeyed<ImpFieldElement>(
    grid,
    entries.map((entry) => ({
      key: entry.key,
      create: () => buildConfigField(sectionName, entry.key, entry.val, entry.onUpdate, markDirty, getLoaded, entry.schema),
      update: (el) => {
        const wantType = inferFieldType(entry.val, entry.schema);
        const st = fieldSlotMap.get(el);
        if (st && st.ftype !== wantType) {
          const fresh = buildConfigField(sectionName, entry.key, entry.val, entry.onUpdate, markDirty, getLoaded, entry.schema);
          fresh.dataset.rkey = entry.key;
          el.replaceWith(fresh);
          return;
        }
        syncConfigField(el, entry.key, entry.val, entry.onUpdate, forceFieldSync, entry.schema);
      },
    })),
  );
}

export function getDraftValAtPath(draftConfig: Record<string, unknown>, parts: string[]): unknown {
  let cur: unknown = draftConfig;
  for (const part of parts) {
    if (!isPlainObject(cur)) return undefined;
    cur = cur[part];
  }
  return cur;
}

export function ensureDraftPath(draftConfig: Record<string, unknown>, parts: string[]): Record<string, unknown> {
  let cur: Record<string, unknown> = draftConfig;
  for (const part of parts) {
    if (!isPlainObject(cur[part])) cur[part] = {};
    cur = cur[part] as Record<string, unknown>;
  }
  return cur;
}

export function validateNewKeyName(val: string, target: Record<string, unknown>): string | null {
  if (!val) return 'Enter a key name.';
  if (/\s/.test(val)) return 'Key name cannot contain spaces.';
  if (val in target) return `Key '${val}' already exists.`;
  return null;
}

export function buildSectionTreeNode(
  parts: string[],
  q: string,
  draftConfig: Record<string, unknown>,
  schemaList: ConfigSectionSchema[],
  schemaBySection: Map<string, ConfigSectionSchema>,
): SectionTreeNode {
  const path = parts.join('.');
  const secSchema = schemaBySection.get(path);
  const secVal = getDraftValAtPath(draftConfig, parts);
  const isStoreArray = path === 'stores' && (Array.isArray(secVal) || Boolean(secSchema?.is_array));
  const isObjSection = !isStoreArray && (isPlainObject(secVal) || (secVal === undefined && !secSchema?.is_array));
  const title = secSchema?.title || (Array.isArray(secVal) || secSchema?.is_array ? `[[${path}]]` : `[${path}]`);
  const selfOrTitleMatch = !q || title.toLowerCase().includes(q) || path.toLowerCase().includes(q);

  const schemaFields = new Map<string, ConfigFieldSchema>();
  const scalarKeys: string[] = [];
  const subKeys: string[] = [];
  const matchedFields = new Set<string>();
  const matchedStores = new Set<number>();
  let storesArr: Array<Record<string, unknown>> = [];

  if (isObjSection) {
    const objVal = isPlainObject(secVal) ? secVal : undefined;
    for (const f of secSchema?.fields || []) {
      schemaFields.set(f.key, f);
      scalarKeys.push(f.key);
    }
    const prefix = `${path}.`;
    for (const s of schemaList) {
      if (s.section.startsWith(prefix)) {
        const child = s.section.slice(prefix.length).split('.')[0];
        if (child && !subKeys.includes(child)) subKeys.push(child);
      }
    }
    if (objVal) {
      for (const [k, v] of Object.entries(objVal)) {
        if (isPlainObject(v)) {
          if (!subKeys.includes(k)) subKeys.push(k);
        } else if (!schemaFields.has(k)) {
          scalarKeys.push(k);
        }
      }
    }
    for (const k of scalarKeys) {
      const fSchema = schemaFields.get(k);
      const desc = (fSchema?.description || '').toLowerCase();
      if (selfOrTitleMatch || k.toLowerCase().includes(q) || `${path}.${k}`.toLowerCase().includes(q) || desc.includes(q)) {
        matchedFields.add(k);
      }
    }
  } else if (isStoreArray) {
    storesArr = Array.isArray(secVal) ? (secVal as Array<Record<string, unknown>>) : [];
    storesArr.forEach((entry, idx) => {
      const alias = String(entry?.alias || '').toLowerCase();
      const sp = String(entry?.path || '').toLowerCase();
      if (selfOrTitleMatch || alias.includes(q) || sp.includes(q)) matchedStores.add(idx);
    });
  } else if (selfOrTitleMatch) {
    matchedFields.add(path);
  }

  const children = subKeys.map((sk) => buildSectionTreeNode([...parts, sk], q, draftConfig, schemaList, schemaBySection));
  const descendantPaths: string[] = [];
  for (const ch of children) descendantPaths.push(ch.path, ...ch.descendantPaths);
  const childMatchCount = children.reduce((acc, ch) => acc + ch.matchCount, 0);
  const directMatchCount = isStoreArray ? matchedStores.size : matchedFields.size;
  const anyMatch = !q || selfOrTitleMatch || directMatchCount > 0 || children.some((ch) => ch.anyMatch);
  const matchCount = !q ? 0 : selfOrTitleMatch && directMatchCount === 0 && childMatchCount === 0 ? 1 : directMatchCount + childMatchCount;

  return {
    path,
    parts,
    title,
    isStoreArray,
    isObjSection,
    scalarKeys,
    schemaFields,
    storesArr,
    children,
    descendantPaths,
    selfOrTitleMatch,
    matchedFields,
    matchedStores,
    anyMatch,
    matchCount,
  };
}

export function collectAllPaths(nodes: SectionTreeNode[]): string[] {
  const out: string[] = [];
  for (const n of nodes) out.push(n.path, ...n.descendantPaths);
  return out;
}

export function formatSectionSummary(node: SectionTreeNode): string {
  if (node.isStoreArray) return node.storesArr.length === 1 ? '1 store' : `${node.storesArr.length} stores`;
  if (!node.isObjSection) return '1 entry';
  const parts: string[] = [];
  if (node.scalarKeys.length > 0) parts.push(node.scalarKeys.length === 1 ? '1 key' : `${node.scalarKeys.length} keys`);
  if (node.children.length > 0) parts.push(node.children.length === 1 ? '1 subsection' : `${node.children.length} subsections`);
  return parts.length > 0 ? parts.join(' · ') : 'empty';
}
