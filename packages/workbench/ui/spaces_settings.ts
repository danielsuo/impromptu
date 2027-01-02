// Lazy-loaded Settings -> Spaces manager & fail-closed Share... <imp-confirm-gate> (`specs/multi-user.md`, M5.3).
import { type ConfirmIntent } from '@imp/core/doors';
import { getDefaultImpClient } from '@imp/core/host/client';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import { type ImpCallout, defineCallout } from '@imp/components/callout';
import { defineConfirmGate, type ImpConfirmGate } from '@imp/components/confirm_gate';
import { type ImpField, defineField } from '@imp/components/field';
import { defineIcon } from '@imp/components/icon';
import { type ImpInput, defineInput } from '@imp/components/input';
import { type ImpSelect, defineSelect } from '@imp/components/select';
import { type ImpSwitch, defineSwitch } from '@imp/components/switch';
import { type ImpTabs, type TabsChangeDetail, defineTabs } from '@imp/components/tabs';
import { type ToastOptions, createWorkingToasts } from '@imp/components/toast';
import { sha256HexSync } from './offline_cache';
import {
  type LinkedWorkbenchInfo,
  type SpaceInfo,
  isValidSpaceId,
  normalizeSpaceId,
  sanitizeLinkedWorkbenchUrl,
} from './pages';
import type * as ProfileSettingsModule from './profile_settings';
import type {
  MountedCompactProfileFields,
  ProfileSettingsApi,
  UserProfileData,
  UserProfileSnapshot,
} from './profile_settings';

export type SpaceMemberRole = 'owner' | 'admin' | 'member' | 'guest';
export type SpaceAgentAttachMode = 'off' | 'ro' | 'rw';
export type SpaceAgentQuotaScope = 'team_or_deny' | 'personal_capped';
export type SpacesSubTab = 'members' | 'channels' | 'agents';

export interface SpaceMemberInfo {
  readonly principal: string;
  readonly displayName?: string;
  readonly role: SpaceMemberRole;
  readonly status: 'active' | 'suspended' | 'revoked';
  readonly attachedAgents?: readonly string[];
}

export interface SpaceChannelAclInfo {
  readonly channel: string;
  readonly readRoles: readonly string[];
  readonly writeRoles: readonly string[];
  readonly allowPrincipals?: readonly string[];
  readonly denyPrincipals?: readonly string[];
  readonly ownerOnlyWrite?: boolean;
}

export interface SpaceAgentAttachmentInfo {
  readonly agentName: string;
  readonly sharedHandle: string;
  readonly mode: SpaceAgentAttachMode;
  readonly quotaScope: SpaceAgentQuotaScope;
}

export interface ParsedInviteInput {
  readonly inviteToken: string;
  readonly serverOrigin?: string;
  readonly spaceHint?: string;
}

/** Parsed invite payload plus optional redeeming principal and sign-up profile fields. */
export interface JoinSpaceInput extends ParsedInviteInput {
  readonly principal?: string;
  readonly profile?: UserProfileData;
}

export interface InvitePreviewInfo {
  readonly serverOrigin: string;
  readonly storeId: string;
  readonly displayName: string;
  readonly inviter: string;
  readonly role: SpaceMemberRole;
  readonly storeUid?: string;
}

export interface CreateSpaceInput {
  readonly displayName: string;
  readonly slug: string;
  readonly target: 'local' | 'remote';
  readonly remoteUrl?: string;
}

export interface CreateSpaceResult {
  readonly space: SpaceInfo;
  readonly inviteUrl?: string;
  readonly inviteCode?: string;
}

export interface JoinSpaceResult {
  readonly space: SpaceInfo;
  readonly principal?: string;
  readonly profileSaved?: boolean;
}

export interface SecretInspectionResult {
  readonly hasSecrets: boolean;
  readonly redactedCount: number;
  readonly redactedBody: string;
  readonly redactedTitle?: string;
  readonly summary: string;
}

export interface SharePromoteAttachment {
  readonly id: string;
  readonly name: string;
  readonly size?: number;
}

export interface SharePromoteRequest {
  readonly fromStore: string;
  readonly toStore: string;
  readonly toSpaceLabel: string;
  readonly toStoreUid?: string;
  readonly nodeId: string;
  readonly artifactKind?: 'draft' | 'message_summary' | 'task' | 'knowledge' | 'view_class';
  readonly channel?: string;
  readonly visibility?: 'board' | 'restricted';
  readonly title?: string;
  readonly body: string;
  readonly attachments?: readonly SharePromoteAttachment[];
  readonly redact?: boolean;
  readonly confirmed?: boolean;
  readonly previewDigest?: string;
}

export interface SharePromoteExecuteInput {
  readonly fromStore: string;
  readonly toStore: string;
  readonly toStoreUid?: string;
  readonly nodeId: string;
  readonly artifactKind?: string;
  readonly channel?: string;
  readonly visibility?: string;
  readonly title?: string;
  readonly body: string;
  readonly includeBlobs: readonly string[];
  readonly redact: boolean;
  readonly confirm: true;
  readonly previewDigest: string;
}

export interface SharePromoteOutcome {
  readonly ok: boolean;
  readonly promotedId?: string;
  readonly error?: string;
  readonly redactedCount?: number;
}

export interface SpacesSettingsApi {
  listSpaces?(signal?: AbortSignal): Promise<{ readonly spaces: readonly SpaceInfo[]; readonly linkedWorkbenches: readonly LinkedWorkbenchInfo[] }>;
  createSpace(input: CreateSpaceInput, signal?: AbortSignal): Promise<CreateSpaceResult>;
  previewInvite(input: ParsedInviteInput, signal?: AbortSignal): Promise<InvitePreviewInfo>;
  joinSpace(input: JoinSpaceInput, signal?: AbortSignal): Promise<JoinSpaceResult>;
  listMembers(spaceId: string, signal?: AbortSignal): Promise<readonly SpaceMemberInfo[]>;
  createInvite(spaceId: string, role: SpaceMemberRole, signal?: AbortSignal): Promise<{ readonly inviteUrl: string; readonly inviteCode?: string }>;
  changeMemberRole(spaceId: string, principal: string, role: SpaceMemberRole, storeUid?: string, signal?: AbortSignal): Promise<void>;
  removeMember(spaceId: string, principal: string, storeUid?: string, signal?: AbortSignal): Promise<void>;
  listChannelAcls(spaceId: string, signal?: AbortSignal): Promise<readonly SpaceChannelAclInfo[]>;
  updateChannelAcl(spaceId: string, acl: SpaceChannelAclInfo, storeUid?: string, signal?: AbortSignal): Promise<void>;
  listMyAgents(spaceId: string, signal?: AbortSignal): Promise<readonly SpaceAgentAttachmentInfo[]>;
  setAgentAttachment(
    spaceId: string,
    input: { readonly agentName: string; readonly mode: SpaceAgentAttachMode; readonly quotaScope: SpaceAgentQuotaScope; readonly storeUid?: string },
    signal?: AbortSignal,
  ): Promise<SpaceAgentAttachmentInfo>;
  addLinkedWorkbench(input: { readonly label: string; readonly url: string; readonly pairUnreadBadge?: boolean }, signal?: AbortSignal): Promise<LinkedWorkbenchInfo>;
  removeLinkedWorkbench(id: string, signal?: AbortSignal): Promise<void>;
  executePromote?(input: SharePromoteExecuteInput, signal?: AbortSignal): Promise<SharePromoteOutcome>;
}

export interface SpacesSettingsOptions {
  readonly api: SpacesSettingsApi;
  readonly spaces: readonly SpaceInfo[];
  readonly linkedWorkbenches: readonly LinkedWorkbenchInfo[];
  readonly viewerHandle?: string;
  readonly viewerRole?: SpaceMemberRole;
  readonly onSpacesChange?: (spaces: readonly SpaceInfo[]) => void;
  readonly onLinkedWorkbenchesChange?: (links: readonly LinkedWorkbenchInfo[]) => void;
  readonly onSelectSpace?: (spaceId: string) => void;
  readonly getProfileApi?: (storeId?: string) => Promise<ProfileSettingsApi | null> | ProfileSettingsApi | null;
  readonly getProfileViewer?: () => string;
  readonly onProfileSaved?: (snap: UserProfileSnapshot) => void;
  readonly isOffline?: () => boolean;
  readonly notify?: (opts: ToastOptions) => void;
  readonly confirmGate?: ImpConfirmGate;
  readonly signal: AbortSignal;
}

export interface MountedSpacesSettings {
  sync(next: { readonly spaces: readonly SpaceInfo[]; readonly linkedWorkbenches: readonly LinkedWorkbenchInfo[] }): void;
  selectSpace(spaceId: string): void;
  refresh(): Promise<void>;
  dispose(): void;
}

const INVITE_TOKEN_RE = /^[A-Za-z0-9._:-]{4,256}$/;
const STORE_INVITE_PREFIX = 'impi1.';

function extractStoreInviteUid(token: string): string | null {
  if (!token.startsWith(STORE_INVITE_PREFIX)) return null;
  const parts = token.split('.');
  return parts.length === 3 && parts[1] && parts[2] ? parts[1] : null;
}
const PEM_RE = /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----/g;
const URL_CRED_RE = /\b(https?:\/\/)(?!\[REDACTED(?:_[A-Z_]+)?\]@)([^\s/@:]+:[^\s/@]+)@/gi;
const QUERY_SECRET_RE = /([?&](?:api[_-]?key|auth[_-]?token|access[_-]?token|refresh[_-]?token|client[_-]?secret|private[_-]?key|token|secret|password|passwd|sig|session|code)=)(?!\[REDACTED(?:_[A-Z_]+)?\])([^&#\s]+)/gi;
const AUTH_HDR_RE = /\b((?:authorization|proxy-authorization|x-api-key|x-goog-api-key|cookie|set-cookie)\s*[=:]\s*)(?!\[REDACTED(?:_[A-Z_]+)?\])(?:(?:Bearer|Basic|Digest|Token)\s+)?[^\s,;}\]]+/gi;
const BEARER_RE = /\b(Bearer|Basic)\s+(?!\[REDACTED(?:_[A-Z_]+)?\])[A-Za-z0-9._~+/=-]{6,}/gi;
const KV_SECRET_RE = /\b([a-z0-9_.-]*(?:api[_-]?key|auth[_-]?token|access[_-]?token|refresh[_-]?token|client[_-]?secret|private[_-]?key|password|passwd|secret|token))\s*([=:])\s*(?!\[REDACTED(?:_[A-Z_]+)?\])(?:"[^"]*"|'[^']*'|[^\s,;}\]]+)/gi;
const PREFIXED_KEY_RE = /\b(?:(?:sk|pk|rk|ghp|gho|ghs|ghu|ghr|github_pat|glpat|xox[baprs])[-_][A-Za-z0-9_-]{7,}|AIza[A-Za-z0-9_-]{8,}|ya29\.[0-9A-Za-z_-]{16,}|AKIA[0-9A-Z]{16}|imp_(?:live|test|sess|tok|dev)_[A-Za-z0-9_-]{12,})\b/g;

function redactWithCount(raw: string): { readonly text: string; readonly count: number } {
  if (!raw) return { text: '', count: 0 };
  let count = 0;
  const sub = (s: string, re: RegExp, rep: string): string =>
    s.replace(re, (...args) => {
      count += 1;
      return rep.replace(/\$(\d)/g, (_, idx: string) => String(args[Number(idx)] ?? ''));
    });
  let out = raw;
  out = sub(out, PEM_RE, '[REDACTED_PRIVATE_KEY]');
  out = sub(out, URL_CRED_RE, '$1[REDACTED]@');
  out = sub(out, QUERY_SECRET_RE, '$1[REDACTED]');
  out = sub(out, AUTH_HDR_RE, '$1[REDACTED]');
  out = sub(out, BEARER_RE, '$1 [REDACTED]');
  out = sub(out, KV_SECRET_RE, '$1$2[REDACTED]');
  out = sub(out, PREFIXED_KEY_RE, '[REDACTED]');
  return { text: out, count };
}

/** Scans and redacts secret-bearing promotion payloads fail-closed (`core/src/redact.rs` parity). */
export function inspectPromoteSecrets(body: string, title?: string): SecretInspectionResult {
  const b = redactWithCount(body);
  const t = title ? redactWithCount(title) : { text: '', count: 0 };
  const redactedCount = b.count + t.count;
  const hasSecrets = redactedCount > 0;
  const summary = hasSecrets
    ? `${redactedCount} ${redactedCount === 1 ? 'potential secret' : 'potential secrets'} detected and redacted`
    : 'No secrets detected';
  return {
    hasSecrets,
    redactedCount,
    redactedBody: b.text,
    ...(title !== undefined ? { redactedTitle: t.text } : {}),
    summary,
  };
}

function computePreviewDigest(input: {
  readonly fromStore: string;
  readonly toStore: string;
  readonly nodeId: string;
  readonly channel?: string;
  readonly title?: string;
  readonly body: string;
  readonly includeBlobs: readonly string[];
}): string {
  const canonical = JSON.stringify([
    input.fromStore,
    input.toStore,
    input.nodeId,
    input.channel ?? '',
    input.title ?? '',
    input.body,
    input.includeBlobs,
  ]);
  let h1 = 0x811c9dc5;
  let h2 = 0x9e3779b9;
  for (let i = 0; i < canonical.length; i++) {
    const ch = canonical.charCodeAt(i);
    h1 = Math.imul(h1 ^ ch, 0x01000193) >>> 0;
    h2 = Math.imul(h2 ^ (ch + i), 0x85ebca6b) >>> 0;
  }
  return `prev_${h1.toString(16).padStart(8, '0')}${h2.toString(16).padStart(8, '0')}`;
}

/** Parses `#invite=<tok>` URL fragments (never placing invite tokens in query strings) or raw invite codes. */
export function parseInviteInput(raw: string): ParsedInviteInput | null {
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 1024) return null;
  if (/^[a-z][a-z0-9+.-]*:/i.test(trimmed)) {
    let url: URL;
    try {
      url = new URL(trimmed);
    } catch {
      return null;
    }
    if ((url.protocol !== 'https:' && url.protocol !== 'http:') || url.username || url.password) {
      return null;
    }
    const hash = url.hash.startsWith('#') ? url.hash.slice(1) : url.hash;
    const hashParams = new URLSearchParams(hash);
    const tok = (hashParams.get('invite') ?? '').trim();
    if (!INVITE_TOKEN_RE.test(tok)) return null;
    const spaceHint = normalizeSpaceId(url.searchParams.get('store') ?? url.searchParams.get('space'));
    return {
      inviteToken: tok,
      serverOrigin: url.origin,
      ...(spaceHint ? { spaceHint } : {}),
    };
  }
  if (trimmed.startsWith('#')) {
    const hashParams = new URLSearchParams(trimmed.slice(1));
    const tok = (hashParams.get('invite') ?? '').trim();
    if (!INVITE_TOKEN_RE.test(tok)) return null;
    return { inviteToken: tok };
  }
  if (!INVITE_TOKEN_RE.test(trimmed)) return null;
  return { inviteToken: trimmed };
}

/** Fail-closed promotion executor: rejects unconfirmed or unredacted secret-bearing promotions. */
export async function executeSharePromote(
  req: SharePromoteRequest,
  executePromote: (input: SharePromoteExecuteInput) => Promise<SharePromoteOutcome>,
): Promise<SharePromoteOutcome> {
  if (req.confirmed !== true) {
    return { ok: false, error: 'Confirmation required before sharing to a shared space.' };
  }
  const inspect = inspectPromoteSecrets(req.body, req.title);
  if (inspect.hasSecrets && req.redact === false) {
    return { ok: false, error: 'Secret detected in preview; sharing blocked until redacted and confirmed.' };
  }
  const safeBody = inspect.redactedBody;
  const safeTitle = inspect.redactedTitle;
  const recheck = inspectPromoteSecrets(safeBody, safeTitle);
  if (recheck.hasSecrets) {
    return { ok: false, error: 'Unredacted secret material remains; sharing blocked fail-closed.' };
  }
  const includeBlobs = (req.attachments ?? []).map((a) => a.id).filter(Boolean);
  const digest = req.previewDigest?.trim() || computePreviewDigest({
    fromStore: req.fromStore,
    toStore: req.toStore,
    nodeId: req.nodeId,
    ...(req.channel ? { channel: req.channel } : {}),
    ...(safeTitle !== undefined ? { title: safeTitle } : {}),
    body: safeBody,
    includeBlobs,
  });
  const res = await executePromote({
    fromStore: req.fromStore,
    toStore: req.toStore,
    ...(req.toStoreUid ? { toStoreUid: req.toStoreUid } : {}),
    nodeId: req.nodeId,
    ...(req.artifactKind ? { artifactKind: req.artifactKind } : {}),
    ...(req.channel ? { channel: req.channel } : {}),
    ...(req.visibility ? { visibility: req.visibility } : {}),
    ...(safeTitle !== undefined ? { title: safeTitle } : {}),
    body: safeBody,
    includeBlobs,
    redact: true,
    confirm: true,
    previewDigest: digest,
  });
  return {
    ...res,
    ...(inspect.redactedCount > 0 ? { redactedCount: inspect.redactedCount } : {}),
  };
}

export interface OpenSharePromoteGateOptions {
  readonly doc: Document;
  readonly host?: HTMLElement;
  readonly gate?: ImpConfirmGate;
  readonly request: Omit<SharePromoteRequest, 'confirmed' | 'previewDigest'>;
  readonly executePromote: (input: SharePromoteExecuteInput) => Promise<SharePromoteOutcome>;
  readonly onDone?: (outcome: SharePromoteOutcome) => void;
  readonly notify?: (opts: ToastOptions) => void;
}

/** Opens `<imp-confirm-gate>` showing destination, channel/access, redacted preview, and secret-redaction check. */
export function openSharePromoteGate(opts: OpenSharePromoteGateOptions): {
  readonly gate: ImpConfirmGate;
  readonly inspection: SecretInspectionResult;
  readonly previewDigest: string;
  readonly waitForDecision: () => Promise<boolean>;
} {
  defineConfirmGate();
  const { doc, request } = opts;
  const inspection = inspectPromoteSecrets(request.body, request.title);
  const includeBlobs = (request.attachments ?? []).map((a) => a.id).filter(Boolean);
  const previewDigest = computePreviewDigest({
    fromStore: request.fromStore,
    toStore: request.toStore,
    nodeId: request.nodeId,
    ...(request.channel ? { channel: request.channel } : {}),
    ...(inspection.redactedTitle !== undefined ? { title: inspection.redactedTitle } : {}),
    body: inspection.redactedBody,
    includeBlobs,
  });

  const ownGate = !opts.gate;
  const gate = opts.gate ?? (doc.createElement('imp-confirm-gate') as ImpConfirmGate);
  if (ownGate) {
    gate.id = 'workbench-share-promote-gate';
    (opts.host ?? doc.body)?.append(gate);
  }
  const destLabel = request.toSpaceLabel.trim() || request.toStore;
  const chanLabel = request.channel ? `#${request.channel.replace(/^#+/, '')}` : '#main';
  const visLabel = request.visibility === 'restricted' ? 'Restricted channel' : 'Shared with space';
  const previewSnippet = inspection.redactedBody.trim().replace(/\s+/g, ' ').slice(0, 140) || '(empty)';
  const attSummary = includeBlobs.length > 0
    ? `${includeBlobs.length} ${includeBlobs.length === 1 ? 'attachment' : 'attachments'}`
    : 'None';

  const intent: ConfirmIntent = {
    commandId: 'workbench.space.share',
    title: `Share to ${destLabel}`,
    summary: 'Copies only this item into the shared space. Personal history and memory stay private.',
    target: `${destLabel} · ${chanLabel}`,
    actionLabel: inspection.hasSecrets ? 'Share redacted item' : 'Share to space',
    tone: 'warn',
    capabilities: ['state.write'],
    details: [
      { key: 'Source', value: 'Personal' },
      { key: 'Destination', value: `${destLabel} \u00b7 ${chanLabel} (${visLabel})` },
      { key: 'Preview', value: previewSnippet },
      { key: 'Attachments', value: attSummary },
      { key: 'Secret check', value: inspection.summary },
    ],
    caller: { source: 'pointer', actorLabel: 'User', paneId: null, tainted: false },
  };

  gate.reversibility = 'one-way';
  gate.tone = 'warn';
  gate.requireMatch = '';
  gate.intent = intent;
  gate.onCancel = () => {
    opts.onDone?.({ ok: false, error: 'Cancelled' });
    if (ownGate) gate.remove();
  };
  gate.onConfirm = async () => {
    const outcome = await executeSharePromote(
      {
        ...request,
        redact: true,
        confirmed: true,
        previewDigest,
      },
      opts.executePromote,
    );
    if (!outcome.ok) {
      opts.notify?.({ title: 'Could not share item', description: outcome.error ?? 'Failed', tone: 'danger', durationMs: 4000 });
      if (ownGate) gate.remove();
      opts.onDone?.(outcome);
      return false;
    }
    opts.notify?.({
      title: `Shared to ${destLabel}`,
      ...(inspection.hasSecrets ? { description: inspection.summary } : {}),
      tone: 'ok',
      durationMs: 2800,
    });
    opts.onDone?.(outcome);
    if (ownGate) gate.remove();
    return true;
  };
  gate.open = true;
  return {
    gate,
    inspection,
    previewDigest,
    waitForDecision: () => gate.waitForDecision(),
  };
}

function slugifySpaceName(raw: string): string {
  return raw
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9._-]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 48);
}

function mintSecureToken(byteLen = 24): string {
  const c = globalThis.crypto;
  if (!c || typeof c.getRandomValues !== 'function') {
    throw new Error('Secure random number generator unavailable.');
  }
  const bytes = new Uint8Array(byteLen);
  c.getRandomValues(bytes);
  let bin = '';
  for (let i = 0; i < bytes.length; i += 1) bin += String.fromCharCode(bytes[i]!);
  return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/g, '');
}

function parseMemberRole(raw: unknown): SpaceMemberRole | null {
  return raw === 'owner' || raw === 'admin' || raw === 'member' || raw === 'guest' ? raw : null;
}

function parseMemberStatus(raw: unknown): SpaceMemberInfo['status'] | null {
  return raw === 'active' || raw === 'suspended' || raw === 'revoked' ? raw : null;
}

function parseAgentAttachMode(raw: unknown): SpaceAgentAttachMode | null {
  return raw === 'off' || raw === 'ro' || raw === 'rw' ? raw : null;
}

function parseAgentQuotaScope(raw: unknown): SpaceAgentQuotaScope | null {
  return raw === 'team_or_deny' || raw === 'personal_capped' ? raw : null;
}

/** Default HTTP API adapter for `Settings -> Spaces`. */
export function createHttpSpacesSettingsApi(
  fetcher?: (input: string, init?: RequestInit) => Promise<Response>,
): SpacesSettingsApi {
  const fx = fetcher ?? ((u: string, init?: RequestInit) => getDefaultImpClient().fetch(u, init));
  const reqJson = async <T>(url: string, init: RequestInit = {}): Promise<T> => {
    const res = await fx(url, {
      ...init,
      cache: 'no-store',
      headers: {
        accept: 'application/json',
        ...(init.body ? { 'content-type': 'application/json' } : {}),
        ...(init.headers as Record<string, string> | undefined),
      },
    });
    const body = await res.json().catch(() => null) as Record<string, unknown> | null;
    if (!res.ok) {
      const msg = typeof body?.['error'] === 'string' ? body['error'] : `Request failed (HTTP ${res.status})`;
      throw new Error(msg);
    }
    return (body ?? {}) as T;
  };
  const readTableRows = async (spaceId: string, table: string, signal?: AbortSignal): Promise<readonly Record<string, unknown>[]> => {
    const d = await reqJson<Record<string, unknown>>(`/api/read?store_id=${encodeURIComponent(spaceId)}`, {
      method: 'POST',
      body: JSON.stringify({ TableRows: { table, limit: 200 } }),
      ...(signal ? { signal } : {}),
    });
    const rows = Array.isArray(d['TableRows']) ? d['TableRows'] : (Array.isArray(d['rows']) ? d['rows'] : []);
    return rows.filter((r): r is Record<string, unknown> => Boolean(r) && typeof r === 'object');
  };
  const commitOps = async (
    spaceId: string,
    ops: readonly unknown[],
    storeUid?: string,
    signal?: AbortSignal,
  ): Promise<Record<string, unknown>> =>
    reqJson<Record<string, unknown>>(`/api/commit?store_id=${encodeURIComponent(spaceId)}`, {
      method: 'POST',
      ...(storeUid ? { headers: { 'x-imp-store-uid': storeUid } } : {}),
      body: JSON.stringify({ preconditions: [], ops }),
      ...(signal ? { signal } : {}),
    });

  return {
    async listSpaces(signal) {
      const [d, cfg] = await Promise.all([
        reqJson<Record<string, unknown>>('/api/stores', { method: 'GET', ...(signal ? { signal } : {}) }),
        reqJson<Record<string, unknown>>('/api/config', { method: 'GET', ...(signal ? { signal } : {}) }).catch(() => ({}) as Record<string, unknown>),
      ]);
      const rawSpaces = Array.isArray(d['spaces']) ? d['spaces'] : (Array.isArray(d['mounted_stores']) ? d['mounted_stores'] : []);
      const spaces: SpaceInfo[] = [];
      for (const s of rawSpaces) {
        if (!s || typeof s !== 'object') continue;
        const r = s as Record<string, unknown>;
        const id = normalizeSpaceId(r['store_id'] ?? r['id']);
        if (!id) continue;
        spaces.push({
          id,
          displayName: typeof r['display_name'] === 'string' && r['display_name'].trim() ? r['display_name'].trim() : (id === 'default' ? 'Personal' : id),
          isShared: r['is_shared'] === true || (!r['primary'] && id !== 'default' && id !== 'personal'),
          isPrimary: r['primary'] === true || id === 'default',
          ...(typeof r['store_uid'] === 'string' ? { storeUid: r['store_uid'] } : {}),
          health: 'live',
          waitingForMe: 0,
          openApprovals: 0,
        });
      }
      const uiCfg = (cfg['ui'] && typeof cfg['ui'] === 'object') ? cfg['ui'] as Record<string, unknown> : {};
      const rawLinks = Array.isArray(uiCfg['linked_workbenches'])
        ? uiCfg['linked_workbenches']
        : (Array.isArray(d['linked_workbenches']) ? d['linked_workbenches'] : []);
      const linkedWorkbenches: LinkedWorkbenchInfo[] = [];
      for (const l of rawLinks) {
        if (!l || typeof l !== 'object') continue;
        const r = l as Record<string, unknown>;
        const safe = sanitizeLinkedWorkbenchUrl(r['url']);
        if (!safe) continue;
        linkedWorkbenches.push({
          id: normalizeSpaceId(r['id']) || `link-${linkedWorkbenches.length + 1}`,
          label: typeof r['label'] === 'string' && r['label'].trim() ? r['label'].trim() : new URL(safe).host,
          url: safe,
        });
      }
      return { spaces, linkedWorkbenches };
    },
    async createSpace(input, signal) {
      await reqJson('/api/config', {
        method: 'POST',
        body: JSON.stringify({
          ops: [{
            op: 'set',
            path: `stores.${input.slug}`,
            value: {
              display_name: input.displayName,
              target: input.target,
              ...(input.remoteUrl ? { remote_url: input.remoteUrl } : {}),
            },
          }],
        }),
        ...(signal ? { signal } : {}),
      });
      return {
        space: {
          id: input.slug,
          displayName: input.displayName,
          isShared: true,
          isPrimary: false,
          health: 'live',
          waitingForMe: 0,
          openApprovals: 0,
        },
      };
    },
    async previewInvite(input, signal) {
      const targetId = input.spaceHint || 'default';
      const tokenHash = sha256HexSync(input.inviteToken);
      const rows = await readTableRows(targetId, 'store_invites', signal);
      const hit = rows.find((r) => {
        const vals = (r['values'] && typeof r['values'] === 'object') ? r['values'] as Record<string, unknown> : r;
        return vals['token_hash'] === tokenHash || r['pk'] === tokenHash;
      });
      if (!hit) {
        throw new Error('Invite not found, expired, or revoked.');
      }
      const vals = (hit['values'] && typeof hit['values'] === 'object') ? hit['values'] as Record<string, unknown> : hit;
      const role = parseMemberRole(vals['role']);
      const storeId = normalizeSpaceId(vals['store_id'] ?? targetId);
      const inviter = typeof vals['inviter'] === 'string' ? vals['inviter'].trim() : '';
      if (!role || !storeId || !inviter) {
        throw new Error('Invite metadata is invalid or incomplete.');
      }
      return {
        serverOrigin: input.serverOrigin ?? '',
        storeId,
        displayName: typeof vals['display_name'] === 'string' && vals['display_name'].trim() ? vals['display_name'].trim() : storeId,
        inviter,
        role,
        ...(typeof vals['store_uid'] === 'string' ? { storeUid: vals['store_uid'] } : {}),
      };
    },
    async joinSpace(input, signal) {
      const targetId = input.spaceHint || 'default';
      if (extractStoreInviteUid(input.inviteToken)) {
        let wireProfile: Record<string, string> | null = null;
        if (input.profile) {
          const profMod = await import('./profile_settings.js');
          const checked = profMod.validateProfileDraft(input.profile, { allowEmptyDisplayName: true });
          if (!checked.ok) {
            throw new Error(Object.values(checked.errors).find(Boolean) ?? 'Check your profile fields and try again.');
          }
          wireProfile = profMod.toProfileWirePayload(checked.value);
        }
        const principal = input.principal?.trim() ?? '';
        const redeemed = await reqJson<Record<string, unknown>>(
          `/stores/${encodeURIComponent(targetId)}/api/v1/invites/redeem`,
          {
            method: 'POST',
            body: JSON.stringify({
              invite_token: input.inviteToken,
              ...(principal ? { principal } : {}),
              ...(wireProfile ? { profile: wireProfile } : {}),
            }),
            ...(signal ? { signal } : {}),
          },
        );
        const storeUid = typeof redeemed['store_uid'] === 'string' ? redeemed['store_uid'] : undefined;
        const redeemedPrincipal = typeof redeemed['principal'] === 'string' ? redeemed['principal'] : undefined;
        return {
          space: {
            id: targetId,
            displayName: targetId,
            isShared: true,
            isPrimary: false,
            ...(storeUid ? { storeUid } : {}),
            health: 'live',
            waitingForMe: 0,
            openApprovals: 0,
          },
          profileSaved: Boolean(wireProfile),
          ...(redeemedPrincipal ? { principal: redeemedPrincipal } : {}),
        };
      }
      const tokenHash = sha256HexSync(input.inviteToken);
      await commitOps(targetId, [{
        EmitEvent: {
          kind: 'store.invite.redeem',
          target: `invite:${tokenHash}`,
          payload: {
            token_hash: tokenHash,
            ...(input.serverOrigin ? { server_origin: input.serverOrigin } : {}),
          },
        },
      }], undefined, signal);
      return {
        space: {
          id: targetId,
          displayName: targetId,
          isShared: true,
          isPrimary: false,
          health: 'live',
          waitingForMe: 0,
          openApprovals: 0,
        },
      };
    },
    listMembers: async (spaceId, signal) => {
      const rows = await readTableRows(spaceId, 'store_members', signal);
      const out: SpaceMemberInfo[] = [];
      for (const r of rows) {
        const vals = (r['values'] && typeof r['values'] === 'object') ? r['values'] as Record<string, unknown> : r;
        const principal = typeof vals['principal'] === 'string' ? vals['principal'].trim() : String(r['pk'] ?? '').trim();
        const role = parseMemberRole(vals['role']);
        const status = parseMemberStatus(vals['status'] ?? 'active');
        if (!principal || !role || !status) continue;
        out.push({
          principal,
          ...(typeof vals['display_name'] === 'string' ? { displayName: vals['display_name'] } : {}),
          role,
          status,
        });
      }
      return out;
    },
    createInvite: async (spaceId, role, signal) => {
      const tok = mintSecureToken(24);
      const tokenHash = sha256HexSync(tok);
      await commitOps(spaceId, [{
        TablePut: {
          table: 'store_invites',
          pk: tokenHash,
          values: { token_hash: tokenHash, store_id: spaceId, role },
        },
      }], undefined, signal);
      return { inviteUrl: `#invite=${tok}`, inviteCode: tok };
    },
    changeMemberRole: async (spaceId, principal, role, storeUid, signal) => {
      await commitOps(spaceId, [{
        TablePatch: {
          table: 'store_members',
          pk: principal,
          fields: { role },
        },
      }], storeUid, signal);
    },
    removeMember: async (spaceId, principal, storeUid, signal) => {
      await commitOps(spaceId, [{
        TableDelete: {
          table: 'store_members',
          pk: principal,
        },
      }], storeUid, signal);
    },
    listChannelAcls: async (spaceId, signal) => {
      const rows = await readTableRows(spaceId, 'channel_acls', signal);
      return rows.map((r): SpaceChannelAclInfo => {
        const a = (r['values'] && typeof r['values'] === 'object') ? r['values'] as Record<string, unknown> : r;
        const ch = typeof a['channel'] === 'string' && a['channel'].trim()
          ? a['channel'].trim()
          : (typeof r['pk'] === 'string' && r['pk'].trim() ? r['pk'].trim() : 'main');
        return {
          channel: ch,
          readRoles: Array.isArray(a['read_roles']) ? a['read_roles'].filter((x): x is string => typeof x === 'string') : ['owner', 'admin', 'member'],
          writeRoles: Array.isArray(a['write_roles']) ? a['write_roles'].filter((x): x is string => typeof x === 'string') : ['owner', 'admin', 'member'],
          ...(Array.isArray(a['allow_principals']) ? { allowPrincipals: a['allow_principals'].filter((x): x is string => typeof x === 'string') } : {}),
          ...(Array.isArray(a['deny_principals']) ? { denyPrincipals: a['deny_principals'].filter((x): x is string => typeof x === 'string') } : {}),
          ...(typeof a['owner_only_write'] === 'boolean' ? { ownerOnlyWrite: a['owner_only_write'] } : {}),
        };
      });
    },
    updateChannelAcl: async (spaceId, acl, storeUid, signal) => {
      await commitOps(spaceId, [{
        TablePut: {
          table: 'channel_acls',
          pk: acl.channel,
          values: {
            channel: acl.channel,
            read_roles: acl.readRoles,
            write_roles: acl.writeRoles,
            allow_principals: acl.allowPrincipals ?? [],
            deny_principals: acl.denyPrincipals ?? [],
            owner_only_write: acl.ownerOnlyWrite === true,
          },
        },
      }], storeUid, signal);
    },
    listMyAgents: async (spaceId, signal) => {
      const rows = await readTableRows(spaceId, 'store_agents', signal);
      const out: SpaceAgentAttachmentInfo[] = [];
      for (const r of rows) {
        const vals = (r['values'] && typeof r['values'] === 'object') ? r['values'] as Record<string, unknown> : r;
        const agentName = typeof vals['agent_name'] === 'string' ? vals['agent_name'].trim() : String(r['pk'] ?? '').trim();
        const mode = parseAgentAttachMode(vals['mode'] ?? 'off');
        const quotaScope = parseAgentQuotaScope(vals['quota_scope'] ?? 'team_or_deny');
        if (!agentName || !mode || !quotaScope) continue;
        out.push({
          agentName,
          sharedHandle: typeof vals['shared_handle'] === 'string' && vals['shared_handle'].trim() ? vals['shared_handle'].trim() : agentName,
          mode,
          quotaScope,
        });
      }
      return out;
    },
    setAgentAttachment: async (spaceId, input, signal) => {
      await commitOps(spaceId, [{
        TablePut: {
          table: 'store_agents',
          pk: input.agentName,
          values: {
            agent_name: input.agentName,
            mode: input.mode,
            quota_scope: input.quotaScope,
          },
        },
      }], input.storeUid, signal);
      return {
        agentName: input.agentName,
        sharedHandle: input.agentName,
        mode: input.mode,
        quotaScope: input.quotaScope,
      };
    },
    addLinkedWorkbench: async (input, signal) => {
      const id = normalizeSpaceId(input.label) || `wb-${mintSecureToken(6)}`;
      await reqJson('/api/config', {
        method: 'POST',
        body: JSON.stringify({
          ops: [{
            op: 'set',
            path: `ui.linked_workbenches.${id}`,
            value: { id, label: input.label, url: input.url },
          }],
        }),
        ...(signal ? { signal } : {}),
      });
      return { id, label: input.label, url: input.url };
    },
    removeLinkedWorkbench: async (id, signal) => {
      await reqJson('/api/config', {
        method: 'POST',
        body: JSON.stringify({
          ops: [{ op: 'unset', path: `ui.linked_workbenches.${id}` }],
        }),
        ...(signal ? { signal } : {}),
      });
    },
    executePromote: async (input, signal) => {
      const promotedId = `msg:${mintSecureToken(12)}`;
      const res = await commitOps(
        input.toStore,
        [
          {
            PutNode: {
              id: promotedId,
              tags: [
                'kind:message',
                ...(input.channel ? [`channel:${input.channel}`] : []),
                ...(input.visibility ? [`visibility:${input.visibility}`] : []),
                'promoted',
              ],
              body: {
                text: input.body,
                ...(input.title ? { title: input.title } : {}),
                ...(input.channel ? { channel: input.channel } : {}),
                ...(input.includeBlobs.length > 0 ? { attachments: input.includeBlobs } : {}),
                promoted_from: `imp://store/${input.fromStore}/node/${input.nodeId}`,
                preview_digest: input.previewDigest,
              },
            },
          },
          {
            EmitEvent: {
              kind: 'store.promoted_in',
              target: promotedId,
              payload: { from_store: input.fromStore, node_id: input.nodeId },
            },
          },
        ],
        input.toStoreUid,
        signal,
      );
      return {
        ok: true,
        promotedId: typeof res['promoted_id'] === 'string' ? res['promoted_id'] : promotedId,
      };
    },
  };
}

const SPACES_STYLES = `@layer widgets{
.imp-wb-spaces{display:flex;flex-direction:column;gap:var(--imp-space-3);inline-size:100%;min-inline-size:0;padding-block-start:var(--imp-space-2);content-visibility:visible;contain-intrinsic-size:none;container-type:inline-size;container-name:imp-wb-spaces;box-sizing:border-box}
.imp-wb-spaces-head{display:flex;flex-wrap:wrap;align-items:flex-start;justify-content:space-between;gap:var(--imp-space-2) var(--imp-space-3);min-inline-size:0}
.imp-wb-spaces-head-text{display:flex;flex-direction:column;gap:var(--imp-space-0h);flex:1 1 14rem;min-inline-size:0}
.imp-wb-spaces-head-actions{display:flex;flex-wrap:wrap;align-items:center;gap:var(--imp-space-2);flex:0 0 auto}
.imp-wb-spaces-empty{display:flex;align-items:center;min-inline-size:0;padding:var(--imp-space-2) var(--imp-space-3);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-md);background:var(--imp-surface-1);color:var(--imp-fg-muted);font-size:var(--imp-fs-xs);line-height:var(--imp-lh-prose);box-sizing:border-box}
.imp-wb-spaces-notice{min-inline-size:0;max-inline-size:100%}
.imp-wb-spaces-notice-text{overflow-wrap:anywhere}
.imp-wb-spaces-form{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:var(--imp-space-3);min-inline-size:0;padding:var(--imp-space-3);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-md);background:var(--imp-surface-1);box-sizing:border-box}
.imp-wb-spaces-form-single{grid-template-columns:minmax(0,1fr)}
.imp-wb-spaces-join-profile{min-inline-size:0}
.imp-wb-spaces-field{grid-template-rows:auto auto;row-gap:var(--imp-space-1);inline-size:100%;min-inline-size:0}
.imp-wb-spaces-field>[data-part='label']{font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-medium);color:var(--imp-fg-muted)}
.imp-wb-spaces-field>[data-part='hint']:empty,.imp-wb-spaces-field>[data-part='error']:empty{display:none}
.imp-wb-spaces-field>:is(imp-input,imp-select){inline-size:100%;max-inline-size:100%;min-inline-size:0}
.imp-wb-spaces-form-acts{grid-column:1/-1;display:flex;flex-wrap:wrap;align-items:center;gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-spaces-invite{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:var(--imp-space-2) var(--imp-space-3);min-inline-size:0;padding:var(--imp-space-2) var(--imp-space-3);border:var(--imp-border-width) solid color-mix(in oklab,var(--imp-accent) 42%,var(--imp-border));border-radius:var(--imp-radius-md);background:var(--imp-surface-1);box-sizing:border-box}
.imp-wb-spaces-invite-main{display:flex;flex-direction:column;gap:var(--imp-space-0h);flex:1 1 14rem;min-inline-size:0}
.imp-wb-spaces-invite-title{font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-semibold);color:var(--imp-fg)}
.imp-wb-spaces-invite-url{font-family:var(--imp-font-mono);font-size:var(--imp-fs-2xs);line-height:var(--imp-lh-code);color:var(--imp-fg-muted);overflow-wrap:anywhere;word-break:break-word;direction:ltr;unicode-bidi:isolate;min-inline-size:0}
.imp-wb-spaces-invite-acts{display:flex;flex-wrap:wrap;align-items:center;gap:var(--imp-space-2);flex:0 0 auto}
.imp-wb-spaces-preview{grid-column:1/-1;display:flex;flex-direction:column;gap:var(--imp-space-1);min-inline-size:0;padding:var(--imp-space-2) var(--imp-space-3);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-sm);background:var(--imp-surface-2);font-size:var(--imp-fs-xs);color:var(--imp-fg);box-sizing:border-box}
.imp-wb-spaces-preview-info{font-weight:var(--imp-fw-medium);overflow-wrap:anywhere}
.imp-wb-spaces-preview-fp{font-size:var(--imp-fs-2xs);color:var(--imp-fg-muted);min-inline-size:0}
.imp-wb-spaces-preview-fp>summary{cursor:pointer;display:inline-flex;align-items:center}
.imp-wb-spaces-preview-fp>code{display:block;margin-block-start:var(--imp-space-1);font-family:var(--imp-font-mono);overflow-wrap:anywhere;direction:ltr;unicode-bidi:isolate}
.imp-wb-spaces-active{display:flex;flex-direction:column;gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-spaces-switcher,.imp-wb-spaces-subtabs{inline-size:100%;min-inline-size:0}
.imp-wb-spaces-panel{display:flex;flex-direction:column;gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-spaces-panel-bar{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-spaces-list{display:flex;flex-direction:column;min-inline-size:0;border-block-start:var(--imp-border-width) solid var(--imp-border-subtle)}
.imp-wb-spaces-row{display:grid;grid-template-columns:minmax(0,1fr) auto;align-items:center;gap:var(--imp-space-2);padding-block:var(--imp-space-1);padding-inline:var(--imp-space-1);border-block-end:var(--imp-border-width) solid var(--imp-border-subtle);box-sizing:border-box;min-inline-size:0}
.imp-wb-spaces-row-main{display:flex;align-items:center;gap:var(--imp-space-2);min-inline-size:0;overflow:hidden}
.imp-wb-spaces-row-primary{display:flex;align-items:center;gap:var(--imp-space-1);min-inline-size:0;overflow:hidden;flex:0 1 auto}
.imp-wb-spaces-row-label{font-size:var(--imp-fs-sm);font-weight:var(--imp-fw-medium);line-height:var(--imp-lh-control);color:var(--imp-fg);overflow:hidden;text-overflow:ellipsis;white-space:nowrap;min-inline-size:0;max-inline-size:100%}
.imp-wb-spaces-row-detail{font-size:var(--imp-fs-xs);line-height:var(--imp-lh-control);color:var(--imp-fg-muted);overflow:hidden;text-overflow:ellipsis;white-space:nowrap;min-inline-size:0}
.imp-wb-spaces-row imp-badge{flex:0 0 auto;max-block-size:24px;box-sizing:border-box}
.imp-wb-spaces-row-acts{display:flex;align-items:center;justify-content:flex-end;gap:var(--imp-space-2);flex:0 0 auto;min-inline-size:0}
.imp-wb-spaces-row-link{display:flex;align-items:center;gap:var(--imp-space-2);min-inline-size:0;max-inline-size:100%;flex:1 1 auto;text-decoration:none;color:inherit;border-radius:var(--imp-radius-xs)}
.imp-wb-spaces-ltr{direction:ltr;unicode-bidi:isolate}
.imp-wb-spaces-row-link:hover .imp-wb-spaces-row-label{text-decoration:underline;text-underline-offset:2px}
.imp-wb-spaces-row-link:focus-visible{outline:2px solid var(--imp-focus-ring);outline-offset:-2px}
.imp-wb-spaces-switch-lbl{font-size:var(--imp-fs-xs);color:var(--imp-fg-muted);white-space:nowrap}
.imp-wb-spaces-linked{display:flex;flex-direction:column;gap:var(--imp-space-2);min-inline-size:0;padding-block-start:var(--imp-space-3);border-block-start:var(--imp-border-width) solid var(--imp-border-subtle)}
.imp-wb-spaces-linked-head{display:flex;flex-wrap:wrap;align-items:baseline;justify-content:space-between;gap:var(--imp-space-1) var(--imp-space-3);min-inline-size:0}
.imp-wb-spaces-linked-title{margin:0;font-size:var(--imp-fs-sm);font-weight:var(--imp-fw-semibold);color:var(--imp-fg)}
.imp-wb-spaces-linked-sub{margin:0;font-size:var(--imp-fs-xs);color:var(--imp-fg-muted);overflow-wrap:anywhere}
.imp-wb-spaces-linked-form{display:grid;grid-template-columns:minmax(0,1fr) minmax(0,1.35fr) auto;align-items:end;gap:var(--imp-space-2) var(--imp-space-3);min-inline-size:0}
.imp-wb-spaces-linked-form>imp-button{justify-self:start}
@container imp-wb-spaces (max-inline-size:40rem){
.imp-wb-spaces-form{grid-template-columns:minmax(0,1fr)}
.imp-wb-spaces-linked-form{grid-template-columns:minmax(0,1fr)}
.imp-wb-spaces-row[data-part='space-agent-row'] imp-select{max-inline-size:7rem}
}
@container imp-wb-spaces (max-inline-size:30rem){
.imp-wb-spaces-row-main{flex-direction:column;align-items:flex-start;gap:0}
.imp-wb-spaces-row-primary,.imp-wb-spaces-row-detail{max-inline-size:100%}
.imp-wb-spaces-row-link{flex-direction:column;align-items:flex-start;justify-content:center;gap:0}
.imp-wb-spaces-row[data-part='space-agent-row'] imp-select{max-inline-size:6.5rem}
}
@media (max-width:767.98px){
.imp-wb-spaces-form{grid-template-columns:minmax(0,1fr)}
.imp-wb-spaces-linked-form{grid-template-columns:minmax(0,1fr)}
.imp-wb-spaces-row-main{flex-direction:column;align-items:flex-start;gap:0}
.imp-wb-spaces-row-primary,.imp-wb-spaces-row-detail{max-inline-size:100%}
.imp-wb-spaces-row-link{flex-direction:column;align-items:flex-start;justify-content:center;gap:0}
.imp-wb-spaces-row[data-part='space-agent-row'] imp-select{max-inline-size:6.5rem}
}
@media (any-pointer:coarse){
.imp-wb-spaces-row-link{min-block-size:var(--imp-touch-min);min-inline-size:var(--imp-touch-min)}
.imp-wb-spaces-preview-fp>summary{min-block-size:var(--imp-touch-min)}
.imp-wb-spaces-form imp-button{min-block-size:var(--imp-touch-min);min-inline-size:var(--imp-touch-min)}
.imp-wb-spaces-form imp-input input{min-block-size:var(--imp-touch-min)}
}
@media (forced-colors:active){
.imp-wb-spaces-empty,.imp-wb-spaces-form,.imp-wb-spaces-invite,.imp-wb-spaces-preview,.imp-wb-spaces-list,.imp-wb-spaces-row,.imp-wb-spaces-linked{border-color:CanvasText}
.imp-wb-spaces-invite{border-color:Highlight}
.imp-wb-spaces-row-link{color:LinkText}
}
}`;

const styledSpacesDocs = new WeakSet<Document>();
let spacesMountSeq = 0;

function ensureSpacesStyles(doc: Document): void {
  if (styledSpacesDocs.has(doc)) return;
  const Ctor = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
  if (!Ctor || !Array.isArray(doc.adoptedStyleSheets)) return;
  try {
    const sh = new Ctor();
    sh.replaceSync(SPACES_STYLES);
    doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, sh];
    styledSpacesDocs.add(doc);
  } catch {
    /* ignore non-browser DOM shims */
  }
}

const isPlainEscape = (ev: KeyboardEvent): boolean =>
  ev.key === 'Escape' &&
  !ev.defaultPrevented &&
  !ev.isComposing &&
  ev.keyCode !== 229 &&
  !ev.ctrlKey &&
  !ev.metaKey &&
  !ev.altKey &&
  !ev.shiftKey;

/** Mounts the lazy-loaded `Settings -> Spaces` management UI (0 "Store" jargon in copy). */
export function mountSpacesSettings(host: HTMLElement, opts: SpacesSettingsOptions): MountedSpacesSettings {
  defineBadge();
  defineButton();
  defineCallout();
  defineConfirmGate();
  defineField();
  defineIcon();
  defineInput();
  defineSelect();
  defineSwitch();
  defineTabs();

  const doc = host.ownerDocument;
  ensureSpacesStyles(doc);
  const mountUid = ++spacesMountSeq;
  const ac = new AbortController();
  const sig = { signal: ac.signal };
  const onOuterAbort = (): void => dispose();
  opts.signal.addEventListener('abort', onOuterAbort, { once: true });

  const toasts = createWorkingToasts(doc, ac.signal, opts.notify);
  let spaces: readonly SpaceInfo[] = [...opts.spaces];
  let linked: readonly LinkedWorkbenchInfo[] = [...opts.linkedWorkbenches];
  let selectedSpaceId = spaces.find((s) => s.isShared)?.id ?? '';
  let activeSubTab: SpacesSubTab = 'members';
  let activePanelMode: 'none' | 'create' | 'join' = 'none';
  let members: readonly SpaceMemberInfo[] = [];
  let channelAcls: readonly SpaceChannelAclInfo[] = [];
  let myAgents: readonly SpaceAgentAttachmentInfo[] = [];
  let invitePreview: InvitePreviewInfo | null = null;
  let parsedInvite: ParsedInviteInput | null = null;
  let createdInviteLink = '';
  let createdInviteSpaceId = '';
  let createdInviteSpaceName = '';
  let lastSpaceTabsSig = '';
  let statusNotice: { readonly tone: 'info' | 'warning' | 'danger'; readonly text: string } | null = null;
  let joining = false;
  let joinProfileMod: typeof ProfileSettingsModule | null = null;
  let joinProfileCtrl: MountedCompactProfileFields | null = null;
  let joinProfileLoading: Promise<void> | null = null;
  let disposed = false;

  const mk = <K extends keyof HTMLElementTagNameMap>(tag: K, cls: string, part?: string): HTMLElementTagNameMap[K] => {
    const el = doc.createElement(tag);
    el.className = cls;
    if (part) el.dataset['part'] = part;
    return el;
  };
  const mkBtn = (label: string, action: string, variant: 'primary' | 'secondary' | 'outline' | 'ghost' | 'danger' = 'outline'): ImpButton => {
    const b = doc.createElement('imp-button') as ImpButton;
    b.size = 'sm';
    b.variant = variant;
    b.dataset['action'] = action;
    b.textContent = label;
    return b;
  };
  const mkField = (label: string, control: HTMLElement, required = false, part?: string): ImpField => {
    const f = doc.createElement('imp-field') as ImpField;
    f.className = 'imp-wb-spaces-field';
    f.label = label;
    f.setAttribute('label', label);
    if (required) f.required = true;
    if (part) f.dataset['part'] = part;
    f.append(control);
    return f;
  };

  const root = mk('div', 'imp-wb-settings-sec imp-wb-spaces', 'spaces-root');
  const gate = opts.confirmGate ?? (doc.createElement('imp-confirm-gate') as ImpConfirmGate);
  const ownGate = !opts.confirmGate;
  if (ownGate) {
    gate.id = `workbench-spaces-confirm-${mountUid}`;
    root.append(gate);
  }

  const head = mk('div', 'imp-wb-spaces-head');
  const headText = mk('div', 'imp-wb-spaces-head-text');
  const titleEl = mk('h3', 'imp-wb-settings-sec-title');
  titleEl.textContent = 'Shared spaces';
  const descEl = mk('p', 'imp-wb-settings-sec-desc');
  descEl.textContent = 'Collaborate across Personal and Shared spaces with isolated agent context.';
  headText.append(titleEl, descEl);
  const headActions = mk('div', 'imp-wb-spaces-head-actions');
  const createBtn = mkBtn('Create space', 'open-create-space', 'primary');
  const joinBtn = mkBtn('Join with invite', 'open-join-space', 'secondary');
  const createFormId = `imp-wb-spaces-create-${mountUid}`;
  const joinFormId = `imp-wb-spaces-join-${mountUid}`;
  createBtn.setAttribute('aria-controls', createFormId);
  createBtn.setAttribute('aria-expanded', 'false');
  joinBtn.setAttribute('aria-controls', joinFormId);
  joinBtn.setAttribute('aria-expanded', 'false');
  headActions.append(createBtn, joinBtn);
  head.append(headText, headActions);

  const quietRow = mk('div', 'imp-wb-spaces-empty', 'spaces-quiet-row');
  const quietLabel = doc.createElement('span');
  quietLabel.textContent = 'No shared spaces attached yet.';
  quietRow.append(quietLabel);

  const noticeEl = doc.createElement('imp-callout') as ImpCallout;
  noticeEl.className = 'imp-wb-spaces-notice';
  noticeEl.dataset['part'] = 'spaces-notice';
  noticeEl.hidden = true;
  const noticeSpan = mk('span', 'imp-wb-spaces-notice-text');
  noticeEl.append(noticeSpan);

  // Single-use created invite banner (lives outside createForm so invites from both Create and Members remain visible).
  const createdInviteRow = mk('div', 'imp-wb-spaces-invite', 'created-invite-row');
  createdInviteRow.hidden = true;
  const createdInviteMain = mk('div', 'imp-wb-spaces-invite-main');
  const createdInviteTitle = mk('span', 'imp-wb-spaces-invite-title');
  createdInviteTitle.textContent = 'Single-use invite link';
  const createdInviteCode = mk('code', 'imp-wb-spaces-invite-url', 'created-invite-url');
  createdInviteMain.append(createdInviteTitle, createdInviteCode);
  const createdInviteActs = mk('div', 'imp-wb-spaces-invite-acts');
  const copyCreatedInviteBtn = mkBtn('Copy invite', 'copy-created-invite', 'secondary');
  const dismissCreatedInviteBtn = mkBtn('Dismiss', 'dismiss-created-invite', 'ghost');
  createdInviteActs.append(copyCreatedInviteBtn, dismissCreatedInviteBtn);
  createdInviteRow.append(createdInviteMain, createdInviteActs);

  // Create Space form
  const createForm = mk('form', 'imp-wb-spaces-form', 'space-create-form');
  createForm.id = createFormId;
  createForm.hidden = true;
  const createNameInp = doc.createElement('imp-input') as ImpInput;
  createNameInp.size = 'sm';
  createNameInp.placeholder = 'e.g. Core Runtime';
  createNameInp.setAttribute('aria-label', 'Space name');
  createNameInp.dataset['field'] = 'create-name';
  const createNameField = mkField('Space name', createNameInp, true, 'create-name');

  const createSlugInp = doc.createElement('imp-input') as ImpInput;
  createSlugInp.size = 'sm';
  createSlugInp.placeholder = 'e.g. team-core';
  createSlugInp.setAttribute('aria-label', 'Space slug');
  createSlugInp.dataset['field'] = 'create-slug';
  const createSlugField = mkField('Slug', createSlugInp, false, 'create-slug');

  const createTargetSel = doc.createElement('imp-select') as ImpSelect;
  createTargetSel.size = 'sm';
  createTargetSel.setAttribute('aria-label', 'Hosting target');
  createTargetSel.dataset['field'] = 'create-target';
  createTargetSel.options = [
    { value: 'local', label: 'Local gateway' },
    { value: 'remote', label: 'Remote server' },
  ];
  createTargetSel.value = 'local';
  const createTargetField = mkField('Hosting target', createTargetSel, false, 'create-target');

  const createRemoteInp = doc.createElement('imp-input') as ImpInput;
  createRemoteInp.size = 'sm';
  createRemoteInp.type = 'url';
  createRemoteInp.placeholder = 'https://spaces.example.org';
  createRemoteInp.setAttribute('aria-label', 'Remote server URL');
  createRemoteInp.dataset['field'] = 'create-remote-url';
  createRemoteInp.hidden = true;
  const createRemoteField = mkField('Remote server URL', createRemoteInp, false, 'create-remote-url');
  createRemoteField.hidden = true;

  const createSubmitBtn = mkBtn('Create shared space', 'submit-create-space', 'primary');
  createSubmitBtn.type = 'submit';
  const createCancelBtn = mkBtn('Cancel', 'cancel-create-space', 'ghost');
  const createActRow = mk('div', 'imp-wb-spaces-form-acts');
  createActRow.append(createSubmitBtn, createCancelBtn);
  createForm.append(createNameField, createSlugField, createTargetField, createRemoteField, createActRow);

  // Join Space form
  const joinForm = mk('form', 'imp-wb-spaces-form imp-wb-spaces-form-single', 'space-join-form');
  joinForm.id = joinFormId;
  joinForm.hidden = true;
  const joinInp = doc.createElement('imp-input') as ImpInput;
  joinInp.size = 'sm';
  joinInp.placeholder = 'Paste invite link or code';
  joinInp.setAttribute('aria-label', 'Invite link or code');
  joinInp.dataset['field'] = 'join-invite-input';
  const joinField = mkField('Invite link or code', joinInp, true, 'join-invite-input');

  const joinPrincipalInp = doc.createElement('imp-input') as ImpInput;
  joinPrincipalInp.size = 'sm';
  joinPrincipalInp.placeholder = 'e.g. human:alex';
  joinPrincipalInp.setAttribute('aria-label', 'Account ID');
  joinPrincipalInp.setAttribute('spellcheck', 'false');
  joinPrincipalInp.dataset['field'] = 'join-principal-input';
  const joinPrincipalField = mkField('Account ID', joinPrincipalInp, false, 'join-principal-input');
  joinPrincipalField.hidden = true;

  const joinProfileSlot = mk('div', 'imp-wb-spaces-join-profile', 'join-profile-slot');
  joinProfileSlot.hidden = true;

  const joinPreviewBtn = mkBtn('Preview invite', 'preview-invite', 'primary');
  const joinSubmitBtn = mkBtn('Join space', 'submit-join-space', 'secondary');
  joinSubmitBtn.type = 'submit';
  joinSubmitBtn.disabled = true;
  const joinCancelBtn = mkBtn('Cancel', 'cancel-join-space', 'ghost');
  const joinActRow = mk('div', 'imp-wb-spaces-form-acts');
  joinActRow.append(joinPreviewBtn, joinSubmitBtn, joinCancelBtn);
  const joinPreviewCard = mk('div', 'imp-wb-spaces-preview', 'join-preview');
  joinPreviewCard.hidden = true;
  joinForm.append(joinField, joinPrincipalField, joinProfileSlot, joinActRow, joinPreviewCard);

  // Attached Shared Spaces management
  const activeSpacesWrap = mk('div', 'imp-wb-spaces-active', 'spaces-active-wrap');
  const spaceTabs = doc.createElement('imp-tabs') as ImpTabs;
  spaceTabs.className = 'imp-wb-spaces-switcher';
  spaceTabs.dataset['part'] = 'space-tabs';
  spaceTabs.setAttribute('aria-label', 'Shared spaces');
  spaceTabs.variant = 'pill';

  const subTabs = doc.createElement('imp-tabs') as ImpTabs;
  subTabs.className = 'imp-wb-spaces-subtabs';
  subTabs.dataset['part'] = 'space-subtabs';
  subTabs.setAttribute('aria-label', 'Space sections');
  subTabs.variant = 'line';
  subTabs.tabs = [
    { id: 'members', label: 'Members' },
    { id: 'channels', label: 'Channels' },
    { id: 'agents', label: 'My agents' },
  ];
  subTabs.value = activeSubTab;

  const membersPanel = mk('div', 'imp-wb-spaces-panel', 'space-members-panel');
  membersPanel.dataset['panel'] = 'members';
  const channelsPanel = mk('div', 'imp-wb-spaces-panel', 'space-channels-panel');
  channelsPanel.dataset['panel'] = 'channels';
  const agentsPanel = mk('div', 'imp-wb-spaces-panel', 'space-agents-panel');
  agentsPanel.dataset['panel'] = 'agents';
  subTabs.append(membersPanel, channelsPanel, agentsPanel);
  activeSpacesWrap.append(spaceTabs, subTabs);

  // Linked Workbenches section
  const linkedWrap = mk('div', 'imp-wb-spaces-linked', 'linked-workbenches-panel');
  const linkedHdr = mk('div', 'imp-wb-spaces-linked-head');
  const linkedTitle = mk('h4', 'imp-wb-spaces-linked-title');
  linkedTitle.textContent = 'Linked workbenches';
  const linkedSub = mk('p', 'imp-wb-spaces-linked-sub');
  linkedSub.textContent = 'External Impromptu servers (opens in a new tab).';
  linkedHdr.append(linkedTitle, linkedSub);
  const linkedList = mk('div', 'imp-wb-spaces-list', 'linked-workbenches-list');
  linkedList.hidden = true;
  const linkedForm = mk('form', 'imp-wb-spaces-linked-form', 'linked-workbench-form');
  const linkedLabelInp = doc.createElement('imp-input') as ImpInput;
  linkedLabelInp.size = 'sm';
  linkedLabelInp.placeholder = 'e.g. Research Hub';
  linkedLabelInp.setAttribute('aria-label', 'Linked workbench label');
  linkedLabelInp.dataset['field'] = 'linked-label';
  const linkedLabelField = mkField('Label', linkedLabelInp, false, 'linked-label');

  const linkedUrlInp = doc.createElement('imp-input') as ImpInput;
  linkedUrlInp.size = 'sm';
  linkedUrlInp.type = 'url';
  linkedUrlInp.placeholder = 'https://team.example.org';
  linkedUrlInp.setAttribute('aria-label', 'Linked workbench URL');
  linkedUrlInp.dataset['field'] = 'linked-url';
  const linkedUrlField = mkField('Server URL', linkedUrlInp, true, 'linked-url');

  const linkedAddBtn = mkBtn('Add link', 'add-linked-workbench', 'secondary');
  linkedAddBtn.type = 'submit';
  linkedForm.append(linkedLabelField, linkedUrlField, linkedAddBtn);
  linkedWrap.append(linkedHdr, linkedList, linkedForm);

  root.append(head, quietRow, noticeEl, createdInviteRow, createForm, joinForm, activeSpacesWrap, linkedWrap);
  host.append(root);

  const setNotice = (tone: 'info' | 'warning' | 'danger', text: string): void => {
    statusNotice = { tone, text };
    render();
  };
  const clearNotice = (): void => {
    if (!statusNotice) return;
    statusNotice = null;
    render();
  };
  const showCreatedInvite = (spaceId: string, spaceName: string, inviteUrl: string): void => {
    createdInviteSpaceId = spaceId;
    createdInviteSpaceName = spaceName;
    createdInviteLink = inviteUrl;
    createdInviteTitle.textContent = spaceName ? `Single-use invite for ${spaceName}` : 'Single-use invite link';
    createdInviteCode.textContent = inviteUrl;
    createdInviteRow.hidden = false;
  };
  const clearCreatedInvite = (): void => {
    if (!createdInviteLink && !createdInviteSpaceId && createdInviteRow.hidden) return;
    createdInviteLink = '';
    createdInviteSpaceId = '';
    createdInviteSpaceName = '';
    createdInviteCode.textContent = '';
    createdInviteRow.hidden = true;
  };

  const selectedSpace = (): SpaceInfo | null =>
    spaces.find((s) => s.isShared && s.id === selectedSpaceId) ?? spaces.find((s) => s.isShared) ?? null;

  const loadSelectedSpaceDetails = async (): Promise<void> => {
    const sp = selectedSpace();
    if (!sp || disposed || ac.signal.aborted) {
      members = []; channelAcls = []; myAgents = [];
      render();
      return;
    }
    const sid = sp.id;
    const [m, c, a] = await Promise.all([
      opts.api.listMembers(sid, ac.signal).catch(() => [] as readonly SpaceMemberInfo[]),
      opts.api.listChannelAcls(sid, ac.signal).catch(() => [] as readonly SpaceChannelAclInfo[]),
      opts.api.listMyAgents(sid, ac.signal).catch(() => [] as readonly SpaceAgentAttachmentInfo[]),
    ]);
    if (disposed || ac.signal.aborted || selectedSpace()?.id !== sid) return;
    members = m;
    channelAcls = c;
    myAgents = a;
    render();
  };

  const renderSpaceTabs = (): void => {
    const shared = spaces.filter((s) => s.isShared);
    const cur = selectedSpace();
    spaceTabs.hidden = shared.length === 0;
    const nextSig = shared.map((s) => `${s.id}\u0000${s.displayName}`).join('\u0001');
    if (nextSig !== lastSpaceTabsSig) {
      lastSpaceTabsSig = nextSig;
      spaceTabs.tabs = shared.map((sp) => ({ id: sp.id, label: sp.displayName }));
    }
    if (cur && spaceTabs.value !== cur.id) {
      spaceTabs.value = cur.id;
    }
    if (subTabs.value !== activeSubTab) {
      subTabs.value = activeSubTab;
    }
  };

  const renderMembers = (): void => {
    membersPanel.replaceChildren();
    const sp = selectedSpace();
    if (!sp || activeSubTab !== 'members') {
      membersPanel.hidden = true;
      return;
    }
    membersPanel.hidden = false;
    const bar = mk('div', 'imp-wb-spaces-panel-bar');
    const invBtn = mkBtn('Invite member', 'invite-member', 'secondary');
    invBtn.addEventListener('imp-action', () => {
      void (async () => {
        try {
          const res = await opts.api.createInvite(sp.id, 'member', ac.signal);
          showCreatedInvite(sp.id, sp.displayName, res.inviteUrl);
          toasts.emit({ title: `Single-use invite ready for ${sp.displayName}`, tone: 'ok', durationMs: 2400 });
          render();
        } catch (err) {
          setNotice('danger', err instanceof Error ? err.message : 'Could not create invite.');
        }
      })();
    }, sig);
    bar.append(invBtn);
    membersPanel.append(bar);

    if (members.length === 0) return;
    const listWrap = mk('div', 'imp-wb-spaces-list');
    const activeOwners = members.filter((m) => m.role === 'owner' && m.status === 'active').length;
    for (const m of members) {
      const row = mk('div', 'imp-wb-spaces-row', 'member-row');
      row.dataset['principal'] = m.principal;
      const main = mk('div', 'imp-wb-spaces-row-main');
      const prim = mk('div', 'imp-wb-spaces-row-primary');
      const lbl = mk('span', 'imp-wb-spaces-row-label');
      const handle = m.principal.replace(/^human:/, '');
      lbl.textContent = m.displayName && m.displayName !== handle ? `${m.displayName} (@${handle})` : `@${handle}`;
      const roleBadge = doc.createElement('imp-badge') as ImpBadge;
      roleBadge.size = 'sm';
      roleBadge.tone = m.status === 'revoked' ? 'danger' : m.role === 'owner' ? 'accent' : 'neutral';
      roleBadge.textContent = m.status === 'revoked' ? 'Revoked' : m.role;
      prim.append(lbl, roleBadge);
      main.append(prim);
      if (m.attachedAgents && m.attachedAgents.length > 0) {
        const ag = mk('span', 'imp-wb-spaces-row-detail imp-wb-spaces-ltr');
        ag.textContent = m.attachedAgents.map((x) => `@${x.replace(/^agent:/, '')}`).join(', ');
        main.append(ag);
      }

      const acts = mk('div', 'imp-wb-spaces-row-acts');
      const isAdminRestricted = opts.viewerRole === 'admin' && (m.role === 'owner' || m.role === 'admin');
      const roleSel = doc.createElement('imp-select') as ImpSelect;
      roleSel.size = 'sm';
      roleSel.setAttribute('aria-label', `Role for ${handle}`);
      roleSel.dataset['action'] = 'member-role';
      roleSel.options = opts.viewerRole === 'admin' && !isAdminRestricted
        ? [
            { value: 'member', label: 'Member' },
            { value: 'guest', label: 'Guest' },
          ]
        : [
            { value: 'owner', label: 'Owner' },
            { value: 'admin', label: 'Admin' },
            { value: 'member', label: 'Member' },
            { value: 'guest', label: 'Guest' },
          ];
      roleSel.value = m.role;
      const isLastOwner = m.role === 'owner' && m.status === 'active' && activeOwners <= 1;
      roleSel.disabled = isLastOwner || isAdminRestricted || m.status === 'revoked';
      roleSel.addEventListener('imp-change', () => {
        const nextRole = roleSel.value as SpaceMemberRole;
        if (!nextRole || nextRole === m.role) return;
        void (async () => {
          try {
            await opts.api.changeMemberRole(sp.id, m.principal, nextRole, sp.storeUid, ac.signal);
            toasts.emit({ title: `Updated @${handle} to ${nextRole}`, tone: 'ok', durationMs: 2400 });
            await loadSelectedSpaceDetails();
          } catch (err) {
            roleSel.value = m.role;
            setNotice('danger', err instanceof Error ? err.message : 'Role update failed.');
          }
        })();
      }, sig);

      const rmBtn = mkBtn('Remove', 'remove-member', 'danger');
      rmBtn.disabled = isLastOwner || isAdminRestricted || m.status === 'revoked';
      rmBtn.addEventListener('imp-action', () => {
        gate.reversibility = 'one-way';
        gate.tone = 'danger';
        gate.intent = {
          commandId: 'workbench.space.remove_member',
          title: `Remove @${handle} from ${sp.displayName}?`,
          summary: 'Revokes member access and attached agent tokens immediately.',
          target: sp.displayName,
          actionLabel: 'Remove member',
          tone: 'danger',
          capabilities: ['state.write'],
          caller: { source: 'pointer', actorLabel: 'User', paneId: null, tainted: false },
        };
        gate.onConfirm = async () => {
          try {
            await opts.api.removeMember(sp.id, m.principal, sp.storeUid, ac.signal);
            toasts.emit({ title: `Removed @${handle}`, tone: 'neutral', durationMs: 2600 });
            await loadSelectedSpaceDetails();
            return true;
          } catch (err) {
            setNotice('danger', err instanceof Error ? err.message : 'Could not remove member.');
            return false;
          }
        };
        gate.open = true;
      }, sig);
      acts.append(roleSel, rmBtn);
      row.append(main, acts);
      listWrap.append(row);
    }
    membersPanel.append(listWrap);
  };

  const renderChannels = (): void => {
    channelsPanel.replaceChildren();
    const sp = selectedSpace();
    if (!sp || activeSubTab !== 'channels') {
      channelsPanel.hidden = true;
      return;
    }
    channelsPanel.hidden = false;
    if (channelAcls.length === 0) {
      const empty = mk('div', 'imp-wb-spaces-empty');
      empty.textContent = 'All channels default to readable and writable by all space members.';
      channelsPanel.append(empty);
      return;
    }
    const listWrap = mk('div', 'imp-wb-spaces-list');
    for (const acl of channelAcls) {
      const row = mk('div', 'imp-wb-spaces-row', 'channel-acl-row');
      row.dataset['channel'] = acl.channel;
      const main = mk('div', 'imp-wb-spaces-row-main');
      const prim = mk('div', 'imp-wb-spaces-row-primary');
      const chName = mk('span', 'imp-wb-spaces-row-label');
      chName.textContent = `#${acl.channel}`;
      const isRestricted = (acl.allowPrincipals?.length ?? 0) > 0 || !acl.readRoles.includes('member');
      const badge = doc.createElement('imp-badge') as ImpBadge;
      badge.size = 'sm';
      badge.tone = isRestricted ? 'warn' : 'neutral';
      badge.textContent = isRestricted ? 'Restricted' : 'All members';
      prim.append(chName, badge);
      const detail = mk('span', 'imp-wb-spaces-row-detail');
      detail.textContent = `Read: ${acl.readRoles.join(', ') || 'explicit'}`;
      main.append(prim, detail);

      const acts = mk('div', 'imp-wb-spaces-row-acts');
      const guestSw = doc.createElement('imp-switch') as ImpSwitch;
      guestSw.setAttribute('aria-label', `Allow guests to post in #${acl.channel}`);
      guestSw.dataset['action'] = 'toggle-guest-write';
      guestSw.checked = acl.writeRoles.includes('guest');
      guestSw.addEventListener('imp-change', () => {
        const allow = guestSw.checked;
        const nextRead = allow
          ? [...new Set([...acl.readRoles, 'guest'])]
          : acl.readRoles.filter((r) => r !== 'guest');
        const nextWrite = allow
          ? [...new Set([...acl.writeRoles, 'guest'])]
          : acl.writeRoles.filter((r) => r !== 'guest');
        void (async () => {
          try {
            await opts.api.updateChannelAcl(sp.id, { ...acl, readRoles: nextRead, writeRoles: nextWrite }, sp.storeUid, ac.signal);
            await loadSelectedSpaceDetails();
          } catch (err) {
            guestSw.checked = !allow;
            setNotice('danger', err instanceof Error ? err.message : 'Channel access update failed.');
          }
        })();
      }, sig);
      const guestLbl = mk('span', 'imp-wb-spaces-switch-lbl');
      guestLbl.textContent = 'Allow guests';
      acts.append(guestLbl, guestSw);
      row.append(main, acts);
      listWrap.append(row);
    }
    channelsPanel.append(listWrap);
  };

  const renderAgents = (): void => {
    agentsPanel.replaceChildren();
    const sp = selectedSpace();
    if (!sp || activeSubTab !== 'agents') {
      agentsPanel.hidden = true;
      return;
    }
    agentsPanel.hidden = false;
    const viewer = (opts.viewerHandle ?? 'me').replace(/^human:/, '');
    const list = myAgents.length > 0
      ? myAgents
      : [
          { agentName: 'lead', sharedHandle: `@${viewer}--lead`, mode: 'off' as const, quotaScope: 'team_or_deny' as const },
          { agentName: 'cos', sharedHandle: `@${viewer}--cos`, mode: 'off' as const, quotaScope: 'team_or_deny' as const },
        ];
    const listWrap = mk('div', 'imp-wb-spaces-list');
    for (const ag of list) {
      const row = mk('div', 'imp-wb-spaces-row', 'space-agent-row');
      row.dataset['agentName'] = ag.agentName;
      const main = mk('div', 'imp-wb-spaces-row-main');
      const prim = mk('div', 'imp-wb-spaces-row-primary');
      const lbl = mk('span', 'imp-wb-spaces-row-label imp-wb-spaces-ltr');
      lbl.textContent = ag.sharedHandle;
      prim.append(lbl);
      const note = mk('span', 'imp-wb-spaces-row-detail');
      note.textContent = 'Isolated from Personal';
      main.append(prim, note);

      const acts = mk('div', 'imp-wb-spaces-row-acts');
      const modeSel = doc.createElement('imp-select') as ImpSelect;
      modeSel.size = 'sm';
      modeSel.setAttribute('aria-label', `Access mode for ${ag.sharedHandle}`);
      modeSel.dataset['action'] = `agent-mode:${ag.agentName}`;
      modeSel.options = [
        { value: 'off', label: 'Off' },
        { value: 'ro', label: 'Read-only' },
        { value: 'rw', label: 'Read & reply' },
      ];
      modeSel.value = ag.mode;
      modeSel.addEventListener('imp-change', () => {
        const nextMode: SpaceAgentAttachMode = modeSel.value === 'rw' ? 'rw' : modeSel.value === 'ro' ? 'ro' : 'off';
        if (nextMode === ag.mode) return;
        void (async () => {
          try {
            const updated = await opts.api.setAgentAttachment(
              sp.id,
              { agentName: ag.agentName, mode: nextMode, quotaScope: ag.quotaScope, ...(sp.storeUid ? { storeUid: sp.storeUid } : {}) },
              ac.signal,
            );
            myAgents = list.map((x) => (x.agentName === ag.agentName ? updated : x));
            renderAgents();
          } catch (err) {
            modeSel.value = ag.mode;
            setNotice('danger', err instanceof Error ? err.message : 'Agent attachment update failed.');
          }
        })();
      }, sig);

      const quotaSel = doc.createElement('imp-select') as ImpSelect;
      quotaSel.size = 'sm';
      quotaSel.setAttribute('aria-label', `Quota for ${ag.sharedHandle}`);
      quotaSel.dataset['action'] = 'agent-quota';
      quotaSel.options = [
        { value: 'team_or_deny', label: 'Team quota' },
        { value: 'personal_capped', label: 'Personal (capped)' },
      ];
      quotaSel.value = ag.quotaScope;
      quotaSel.addEventListener('imp-change', () => {
        const nextQ = quotaSel.value === 'personal_capped' ? 'personal_capped' : 'team_or_deny';
        void (async () => {
          try {
            const updated = await opts.api.setAgentAttachment(
              sp.id,
              { agentName: ag.agentName, mode: ag.mode, quotaScope: nextQ, ...(sp.storeUid ? { storeUid: sp.storeUid } : {}) },
              ac.signal,
            );
            myAgents = list.map((x) => (x.agentName === ag.agentName ? updated : x));
            renderAgents();
          } catch (err) {
            quotaSel.value = ag.quotaScope;
            setNotice('danger', err instanceof Error ? err.message : 'Quota update failed.');
          }
        })();
      }, sig);
      acts.append(modeSel, quotaSel);
      row.append(main, acts);
      listWrap.append(row);
    }
    agentsPanel.append(listWrap);
  };

  const renderLinked = (): void => {
    linkedList.replaceChildren();
    let count = 0;
    for (const l of linked) {
      const safe = sanitizeLinkedWorkbenchUrl(l.url);
      if (!safe) continue;
      count += 1;
      const row = mk('div', 'imp-wb-spaces-row', 'linked-workbench-row');
      row.dataset['linkId'] = l.id;
      const main = mk('div', 'imp-wb-spaces-row-main');
      const a = doc.createElement('a');
      a.className = 'imp-wb-spaces-row-link';
      a.href = safe;
      a.target = '_blank';
      a.rel = 'noopener noreferrer';
      const lbl = mk('span', 'imp-wb-spaces-row-label');
      lbl.textContent = l.label;
      const urlEl = mk('span', 'imp-wb-spaces-row-detail imp-wb-spaces-ltr');
      urlEl.textContent = safe;
      a.append(lbl, urlEl);
      main.append(a);

      const acts = mk('div', 'imp-wb-spaces-row-acts');
      const rmBtn = mkBtn('Remove', 'remove-linked-workbench', 'ghost');
      rmBtn.addEventListener('imp-action', () => {
        void (async () => {
          try {
            await opts.api.removeLinkedWorkbench(l.id, ac.signal);
            linked = linked.filter((x) => x.id !== l.id);
            opts.onLinkedWorkbenchesChange?.(linked);
            render();
          } catch (err) {
            setNotice('danger', err instanceof Error ? err.message : 'Could not remove linked workbench.');
          }
        })();
      }, sig);
      acts.append(rmBtn);
      row.append(main, acts);
      linkedList.append(row);
    }
    linkedList.hidden = count === 0;
  };

  function render(): void {
    if (disposed) return;
    const shared = spaces.filter((s) => s.isShared);
    const cur = selectedSpace();
    if (createdInviteSpaceId && cur && cur.id !== createdInviteSpaceId) {
      clearCreatedInvite();
    } else if (createdInviteSpaceId && !cur) {
      clearCreatedInvite();
    }

    quietRow.hidden = shared.length > 0 || activePanelMode !== 'none';
    activeSpacesWrap.hidden = shared.length === 0;
    createForm.hidden = activePanelMode !== 'create';
    joinForm.hidden = activePanelMode !== 'join';
    const isRemote = createTargetSel.value === 'remote';
    createRemoteField.hidden = !isRemote;
    createRemoteInp.hidden = !isRemote;

    createBtn.setAttribute('aria-expanded', activePanelMode === 'create' ? 'true' : 'false');
    joinBtn.setAttribute('aria-expanded', activePanelMode === 'join' ? 'true' : 'false');
    createBtn.variant = activePanelMode === 'none' ? 'primary' : (activePanelMode === 'create' ? 'secondary' : 'outline');
    joinBtn.variant = activePanelMode === 'create' ? 'outline' : 'secondary';

    createdInviteRow.hidden = !createdInviteLink;
    if (createdInviteLink) {
      createdInviteTitle.textContent = createdInviteSpaceName
        ? `Single-use invite for ${createdInviteSpaceName}`
        : 'Single-use invite link';
      createdInviteCode.textContent = createdInviteLink;
    }

    noticeEl.hidden = !statusNotice;
    if (statusNotice) {
      noticeEl.tone = statusNotice.tone;
      noticeSpan.textContent = statusNotice.text;
    }
    const liveParsed = activePanelMode === 'join' ? parseInviteInput(joinInp.value) : null;
    const storeInviteUid = liveParsed ? extractStoreInviteUid(liveParsed.inviteToken) : null;
    const isStoreInvite = Boolean(storeInviteUid);
    joinPrincipalField.hidden = !isStoreInvite;
    joinPreviewBtn.hidden = isStoreInvite;
    const appendFingerprint = (uid: string): void => {
      const det = mk('details', 'imp-wb-spaces-preview-fp');
      const sum = doc.createElement('summary');
      sum.textContent = 'Space fingerprint';
      const fp = doc.createElement('code');
      fp.textContent = uid;
      det.append(sum, fp);
      joinPreviewCard.append(det);
    };
    if (invitePreview) {
      joinPreviewCard.hidden = false;
      joinPreviewCard.replaceChildren();
      const info = mk('span', 'imp-wb-spaces-preview-info');
      info.textContent = `${invitePreview.displayName} \u00b7 ${invitePreview.serverOrigin} \u00b7 invited by @${invitePreview.inviter.replace(/^human:/, '')} as ${invitePreview.role}`;
      joinPreviewCard.append(info);
      if (invitePreview.storeUid) appendFingerprint(invitePreview.storeUid);
      joinPreviewBtn.variant = 'secondary';
      joinSubmitBtn.variant = 'primary';
      joinSubmitBtn.disabled = joining;
    } else if (isStoreInvite && liveParsed && storeInviteUid) {
      joinPreviewCard.hidden = false;
      joinPreviewCard.replaceChildren();
      const info = mk('span', 'imp-wb-spaces-preview-info');
      info.textContent = `Store invite \u00b7 ${liveParsed.serverOrigin || liveParsed.spaceHint || 'default'}`;
      joinPreviewCard.append(info);
      appendFingerprint(storeInviteUid);
      joinSubmitBtn.variant = 'primary';
      joinSubmitBtn.disabled = joining;
    } else {
      joinPreviewCard.hidden = true;
      joinPreviewBtn.variant = 'primary';
      joinSubmitBtn.variant = 'secondary';
      joinSubmitBtn.disabled = true;
    }
    if (joinProfileCtrl) {
      if (invitePreview?.role === 'guest') {
        joinProfileCtrl.setDisabled(true, 'Guest invites are read-only and cannot set a profile.');
      } else {
        joinProfileCtrl.setDisabled(joining);
      }
    }
    renderSpaceTabs();
    renderMembers();
    renderChannels();
    renderAgents();
    renderLinked();
  }

  const closeActiveForm = (restoreTo: 'create' | 'join'): void => {
    activePanelMode = 'none';
    if (restoreTo === 'join') {
      invitePreview = null;
      parsedInvite = null;
    }
    render();
    (restoreTo === 'create' ? createBtn : joinBtn).focus();
  };

  createBtn.addEventListener('imp-action', () => {
    clearNotice();
    const next = activePanelMode === 'create' ? 'none' : 'create';
    if (activePanelMode === 'join') {
      invitePreview = null;
      parsedInvite = null;
    }
    activePanelMode = next;
    render();
  }, sig);
  const ensureJoinProfile = (): void => {
    if (joinProfileCtrl || joinProfileLoading || disposed || ac.signal.aborted) return;
    joinProfileLoading = import('./profile_settings.js')
      .then(async (mod) => {
        if (disposed || ac.signal.aborted) return;
        joinProfileMod = mod;
        const fallback = (opts.getProfileViewer?.() ?? opts.viewerHandle ?? '').trim();
        const ctrl = mod.mountCompactProfileFields(joinProfileSlot, {
          idPrefix: 'imp-wb-join-profile',
          ...(fallback ? { fallbackName: fallback } : {}),
          ...(opts.isOffline ? { isOffline: opts.isOffline } : {}),
          signal: ac.signal,
        });
        joinProfileCtrl = ctrl;
        joinProfileSlot.hidden = false;
        if (invitePreview?.role === 'guest') {
          ctrl.setDisabled(true, 'Guest invites are read-only and cannot set a profile.');
        } else if (joining) {
          ctrl.setDisabled(true);
        }
        if (opts.getProfileApi) {
          const api = await Promise.resolve(opts.getProfileApi()).catch(() => null);
          if (!disposed && !ac.signal.aborted && api?.uploadAvatar) {
            ctrl.setUploadAvatar((file, s) => api.uploadAvatar!(file, s));
          }
        }
      })
      .catch(() => {
        joinProfileLoading = null;
      });
  };

  joinBtn.addEventListener('imp-action', () => {
    clearNotice();
    const next = activePanelMode === 'join' ? 'none' : 'join';
    if (next !== 'join') {
      invitePreview = null;
      parsedInvite = null;
    } else {
      ensureJoinProfile();
    }
    activePanelMode = next;
    render();
  }, sig);
  createCancelBtn.addEventListener('imp-action', () => {
    closeActiveForm('create');
  }, sig);
  joinCancelBtn.addEventListener('imp-action', () => {
    closeActiveForm('join');
  }, sig);
  createForm.addEventListener('keydown', (ev) => {
    if (activePanelMode === 'create' && !createTargetSel.open && isPlainEscape(ev)) {
      ev.preventDefault();
      ev.stopPropagation();
      closeActiveForm('create');
    }
  }, sig);
  joinForm.addEventListener('keydown', (ev) => {
    if (activePanelMode === 'join' && isPlainEscape(ev)) {
      ev.preventDefault();
      ev.stopPropagation();
      closeActiveForm('join');
    }
  }, sig);
  createBtn.addEventListener('keydown', (ev) => {
    if (activePanelMode === 'create' && isPlainEscape(ev)) {
      ev.preventDefault();
      ev.stopPropagation();
      closeActiveForm('create');
    }
  }, sig);
  joinBtn.addEventListener('keydown', (ev) => {
    if (activePanelMode === 'join' && isPlainEscape(ev)) {
      ev.preventDefault();
      ev.stopPropagation();
      closeActiveForm('join');
    }
  }, sig);

  createTargetSel.addEventListener('imp-change', () => render(), sig);
  const onJoinInviteInput = (): void => {
    const nextParsed = parseInviteInput(joinInp.value);
    const nextIsStore = Boolean(nextParsed && extractStoreInviteUid(nextParsed.inviteToken));
    const wasStore = !joinPrincipalField.hidden;
    if (invitePreview || parsedInvite || nextIsStore !== wasStore || nextIsStore) {
      invitePreview = null;
      parsedInvite = null;
      render();
    }
  };
  joinInp.addEventListener('imp-input', onJoinInviteInput, sig);
  joinInp.addEventListener('input', onJoinInviteInput, sig);

  createForm.addEventListener('submit', (ev) => {
    ev.preventDefault();
    clearNotice();
    const displayName = createNameInp.value.trim();
    const slug = normalizeSpaceId(createSlugInp.value.trim() || slugifySpaceName(displayName));
    const target = createTargetSel.value === 'remote' ? 'remote' : 'local';
    const remoteUrl = target === 'remote' ? sanitizeLinkedWorkbenchUrl(createRemoteInp.value) : '';
    if (!displayName || !isValidSpaceId(slug)) {
      setNotice('warning', 'Enter a valid space name and slug (lowercase letters, digits, hyphens).');
      return;
    }
    if (target === 'remote' && !remoteUrl) {
      setNotice('warning', 'Enter a valid http(s) server URL without credentials.');
      return;
    }
    void (async () => {
      try {
        const res = await opts.api.createSpace(
          { displayName, slug, target, ...(remoteUrl ? { remoteUrl } : {}) },
          ac.signal,
        );
        spaces = [...spaces.filter((s) => s.id !== res.space.id), res.space];
        selectedSpaceId = res.space.id;
        opts.onSpacesChange?.(spaces);
        if (res.inviteUrl) {
          showCreatedInvite(res.space.id, res.space.displayName, res.inviteUrl);
        } else {
          clearCreatedInvite();
        }
        createNameInp.value = '';
        createSlugInp.value = '';
        createRemoteInp.value = '';
        toasts.emit({ title: `Created ${res.space.displayName}`, tone: 'ok', durationMs: 2600 });
        activePanelMode = 'none';
        await loadSelectedSpaceDetails();
      } catch (err) {
        setNotice('danger', err instanceof Error ? err.message : 'Could not create shared space.');
      }
    })();
  }, sig);

  copyCreatedInviteBtn.addEventListener('imp-action', () => {
    if (!createdInviteLink) return;
    void doc.defaultView?.navigator?.clipboard?.writeText?.(createdInviteLink).catch(() => undefined);
    toasts.emit({ title: 'Invite link copied', tone: 'ok', durationMs: 2000 });
  }, sig);
  dismissCreatedInviteBtn.addEventListener('imp-action', () => {
    clearCreatedInvite();
    render();
  }, sig);

  joinPreviewBtn.addEventListener('imp-action', () => {
    clearNotice();
    const parsed = parseInviteInput(joinInp.value);
    if (!parsed) {
      invitePreview = null;
      parsedInvite = null;
      setNotice('warning', 'Paste a valid invite link (#invite=...) or invite code.');
      return;
    }
    parsedInvite = parsed;
    void (async () => {
      try {
        invitePreview = await opts.api.previewInvite(parsed, ac.signal);
        render();
      } catch (err) {
        invitePreview = null;
        setNotice('danger', err instanceof Error ? err.message : 'Could not preview invite.');
      }
    })();
  }, sig);

  joinForm.addEventListener('submit', (ev) => {
    ev.preventDefault();
    if (joining) return;
    clearNotice();
    const parsed = parsedInvite ?? parseInviteInput(joinInp.value);
    if (!parsed) {
      setNotice('warning', 'Paste a valid invite link (#invite=...) or invite code.');
      return;
    }
    const isStoreInvite = Boolean(extractStoreInviteUid(parsed.inviteToken));
    const principal = isStoreInvite ? joinPrincipalInp.value.trim() : '';
    let profileToSave: UserProfileData | undefined;
    if (joinProfileCtrl && invitePreview?.role !== 'guest') {
      if (joinProfileCtrl.isUploading()) {
        setNotice('warning', 'Wait for your profile photo upload to finish.');
        return;
      }
      if (joinProfileCtrl.isDirty() || joinProfileCtrl.hasValue()) {
        const checked = joinProfileCtrl.validate({ focusInvalid: true });
        if (!checked.ok) {
          setNotice('warning', 'Fix the highlighted profile field before joining.');
          joinProfileCtrl.validate({ focusInvalid: true });
          return;
        }
        if (joinProfileMod?.hasSavedProfile(checked.value)) {
          profileToSave = checked.value;
        }
      }
    }
    const joinInput: JoinSpaceInput = (principal || profileToSave)
      ? {
          ...parsed,
          ...(principal ? { principal } : {}),
          ...(profileToSave ? { profile: profileToSave } : {}),
        }
      : parsed;
    joining = true;
    render();
    void (async () => {
      try {
        const res = await opts.api.joinSpace(joinInput, ac.signal);
        if (disposed || ac.signal.aborted) return;
        spaces = [...spaces.filter((s) => s.id !== res.space.id), res.space];
        selectedSpaceId = res.space.id;
        clearCreatedInvite();
        opts.onSpacesChange?.(spaces);
        let profileWarn = '';
        if (profileToSave && joinProfileMod) {
          const viewer = opts.getProfileViewer?.()?.trim();
          if (res.profileSaved && res.principal) {
            const snap: UserProfileSnapshot = {
              principal: res.principal,
              version: 1,
              tags: ['actor', 'human'],
              writable: true,
              profile: profileToSave,
            };
            joinProfileMod.applySavedProfileToDocument(doc, snap, viewer);
            if (opts.viewerHandle && res.principal === opts.viewerHandle) {
              opts.onProfileSaved?.(snap);
            }
          } else if (!res.profileSaved && opts.getProfileApi) {
            try {
              const pApi = await Promise.resolve(opts.getProfileApi(res.space.id));
              if (pApi && !disposed && !ac.signal.aborted) {
                const saved = await joinProfileMod.saveSignupProfile(pApi, profileToSave, {
                  mergeOnly: true,
                  doc,
                  ...(viewer ? { ownerAlias: viewer } : {}),
                  signal: ac.signal,
                });
                if (saved && !disposed && !ac.signal.aborted) opts.onProfileSaved?.(saved);
              }
            } catch (pErr) {
              profileWarn = pErr instanceof Error ? pErr.message : 'Could not save profile.';
            }
          }
        }
        invitePreview = null;
        parsedInvite = null;
        joinInp.value = '';
        joinPrincipalInp.value = '';
        joinProfileCtrl?.reset();
        activePanelMode = 'none';
        joining = false;
        toasts.emit({
          title: `Joined ${res.space.displayName}`,
          description: 'Personal agents stay off until attached.',
          tone: 'ok',
          durationMs: 3200,
        });
        await loadSelectedSpaceDetails();
        if (profileWarn && !disposed) {
          setNotice('warning', `Joined ${res.space.displayName}, but could not save profile: ${profileWarn}`);
        }
      } catch (err) {
        joining = false;
        setNotice('danger', err instanceof Error ? err.message : 'Could not join shared space.');
      }
    })();
  }, sig);

  spaceTabs.addEventListener('imp-change', (ev) => {
    const nextId = (ev as CustomEvent<TabsChangeDetail>).detail?.value ?? spaceTabs.value;
    if (!nextId || nextId === selectedSpaceId) return;
    selectedSpaceId = nextId;
    clearCreatedInvite();
    void loadSelectedSpaceDetails();
  }, sig);

  subTabs.addEventListener('imp-change', (ev) => {
    const next = (ev as CustomEvent<TabsChangeDetail>).detail?.value ?? subTabs.value;
    if (next !== 'members' && next !== 'channels' && next !== 'agents') return;
    if (next === activeSubTab) return;
    activeSubTab = next;
    render();
  }, sig);

  linkedForm.addEventListener('submit', (ev) => {
    ev.preventDefault();
    clearNotice();
    const label = linkedLabelInp.value.trim();
    const safeUrl = sanitizeLinkedWorkbenchUrl(linkedUrlInp.value);
    if (!safeUrl) {
      setNotice('warning', 'Enter a valid http(s) workbench URL without embedded credentials.');
      return;
    }
    void (async () => {
      try {
        const added = await opts.api.addLinkedWorkbench(
          { label: label || new URL(safeUrl).host, url: safeUrl },
          ac.signal,
        );
        linked = [...linked.filter((x) => x.id !== added.id), added];
        opts.onLinkedWorkbenchesChange?.(linked);
        linkedLabelInp.value = '';
        linkedUrlInp.value = '';
        toasts.emit({ title: `Added ${added.label}`, tone: 'ok', durationMs: 2200 });
        render();
      } catch (err) {
        setNotice('danger', err instanceof Error ? err.message : 'Could not add linked workbench.');
      }
    })();
  }, sig);

  render();
  if (selectedSpace()) void loadSelectedSpaceDetails();

  function dispose(): void {
    if (disposed) return;
    disposed = true;
    opts.signal.removeEventListener('abort', onOuterAbort);
    ac.abort();
    toasts.clear();
    root.remove();
  }

  return {
    sync(next) {
      if (disposed) return;
      spaces = [...next.spaces];
      linked = [...next.linkedWorkbenches];
      if (!selectedSpace()) selectedSpaceId = spaces.find((s) => s.isShared)?.id ?? '';
      render();
    },
    selectSpace(spaceId) {
      if (spaceId !== selectedSpaceId) clearCreatedInvite();
      selectedSpaceId = spaceId;
      void loadSelectedSpaceDetails();
    },
    async refresh() {
      if (disposed) return;
      if (opts.api.listSpaces) {
        const d = await opts.api.listSpaces(ac.signal);
        spaces = d.spaces;
        linked = d.linkedWorkbenches;
        opts.onSpacesChange?.(spaces);
        opts.onLinkedWorkbenchesChange?.(linked);
      }
      await loadSelectedSpaceDetails();
    },
    dispose,
  };
}
