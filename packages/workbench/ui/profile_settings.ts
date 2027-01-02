// Lazy-loaded Settings -> Profile editor backed by the authenticated caller's `human:<id>` actor node.
import type { ImpClient } from '@imp/core/host/client';
import { type ImpAvatar, defineAvatar } from '@imp/components/avatar';
import { type ImpButton, defineButton } from '@imp/components/button';
import { type CalloutTone, type ImpCallout, defineCallout } from '@imp/components/callout';
import { type ImpField, defineField } from '@imp/components/field';
import { type ImpIcon, defineIcon } from '@imp/components/icon';
import { type ImpInput, defineInput } from '@imp/components/input';
import {
  type AuthorProfile,
  isSafeProfileAvatarPath,
  resolveMessageAuthorProfile,
  setDocumentAuthorProfileOverride,
  watchDocumentAuthorProfiles,
} from '@imp/components/message_helpers';
import { type ImpTextarea, defineTextarea } from '@imp/components/textarea';
import { type ToastOptions, createWorkingToasts } from '@imp/components/toast';

export const MAX_PROFILE_DISPLAY_NAME_CHARS = 128;
export const MAX_PROFILE_HANDLE_BYTES = 32;
export const MAX_PROFILE_TITLE_CHARS = 128;
export const MAX_PROFILE_BIO_CHARS = 500;
export const MAX_PROFILE_AVATAR_UPLOAD_BYTES = 2 * 1024 * 1024;
export const ALLOWED_PROFILE_AVATAR_MIMES: ReadonlySet<string> = new Set([
  'image/png',
  'image/jpeg',
  'image/webp',
  'image/gif',
]);

const PROFILE_NODE_MAX_BODY_BYTES = 65_536;
const PROFILE_REQUIRED_TAGS = ['actor', 'human'] as const;
const PROFILE_HANDLE_RE = /^[a-z0-9](?:[a-z0-9._-]{0,30}[a-z0-9])?$/;
const SHA256_HEX_RE = /^[0-9a-f]{64}$/i;
// Matches Rust `char::is_control()` (C0, DEL, and C1).
const CTRL_ANY_RE = /[\u0000-\u001f\u007f-\u009f]/;
const CTRL_EXCEPT_LF_RE = /[\u0000-\u0009\u000b-\u001f\u007f-\u009f]/;

export interface UserProfileData {
  readonly displayName: string;
  readonly handle: string;
  readonly title: string;
  readonly bio: string;
  readonly avatar: string;
}

export type ProfileFieldKey = 'displayName' | 'handle' | 'title' | 'bio' | 'avatar';

export type ProfileFieldErrors = Partial<Record<ProfileFieldKey, string>>;

export type ProfileValidationResult =
  | { readonly ok: true; readonly value: UserProfileData }
  | { readonly ok: false; readonly errors: ProfileFieldErrors };

export interface UserProfileSnapshot {
  readonly principal: string;
  readonly version: number;
  readonly tags: readonly string[];
  readonly writable: boolean;
  readonly profile: UserProfileData;
}

export interface SaveProfileInput {
  readonly principal: string;
  readonly expectedVersion: number;
  readonly tags: readonly string[];
  readonly previous: UserProfileData;
  readonly profile: UserProfileData;
  readonly allowEmptyDisplayName?: boolean;
}

export interface ProfileSettingsApi {
  load(signal?: AbortSignal): Promise<UserProfileSnapshot>;
  save(input: SaveProfileInput, signal?: AbortSignal): Promise<UserProfileSnapshot>;
  uploadAvatar?(file: File, signal?: AbortSignal): Promise<string>;
}

export interface ProfileSettingsCues {
  readonly status?: string;
}

export interface MountProfileSettingsOptions {
  readonly api: ProfileSettingsApi;
  readonly getViewer?: () => string;
  readonly isShared?: () => boolean;
  readonly isOffline?: () => boolean;
  readonly onCues?: (cues: ProfileSettingsCues) => void;
  readonly onLayout?: () => void;
  readonly notify?: (opts: ToastOptions) => void;
  readonly signal: AbortSignal;
}

export interface MountedProfileSettings {
  sync(open: boolean): void;
  refresh(): Promise<void>;
  reset(): void;
  dispose(): void;
}

export const EMPTY_USER_PROFILE: UserProfileData = Object.freeze({
  displayName: '',
  handle: '',
  title: '',
  bio: '',
  avatar: '',
});

const FIELD_TO_WIRE: readonly (readonly [ProfileFieldKey, string])[] = [
  ['displayName', 'display_name'],
  ['handle', 'handle'],
  ['title', 'title'],
  ['bio', 'bio'],
  ['avatar', 'avatar'],
];

const isObj = (v: unknown): v is Record<string, unknown> =>
  v !== null && typeof v === 'object' && !Array.isArray(v);

const asTrim = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');

const charCount = (s: string): number => {
  let n = 0;
  for (const _ch of s) n += 1;
  return n;
};

export function hasSavedProfile(p: UserProfileData): boolean {
  return Boolean(p.displayName || p.handle || p.title || p.bio || p.avatar);
}

export function sameProfileData(a: UserProfileData, b: UserProfileData): boolean {
  return a.displayName === b.displayName
    && a.handle === b.handle
    && a.title === b.title
    && a.bio === b.bio
    && a.avatar === b.avatar;
}

/** Extracts normalized editable profile fields from a `human:<id>` actor node body. */
export function parseProfileBody(body: unknown): UserProfileData {
  if (!isObj(body)) return EMPTY_USER_PROFILE;
  const rawAv = asTrim(body['avatar']);
  return {
    displayName: asTrim(body['display_name']),
    handle: asTrim(body['handle']),
    title: asTrim(body['title']),
    bio: asTrim(body['bio']),
    avatar: rawAv && isSafeProfileAvatarPath(rawAv) ? rawAv : '',
  };
}

/** Validates and normalizes an editable profile draft in parity with Rust Store validation. */
export function validateProfileDraft(
  draft: UserProfileData,
  opts?: { readonly allowEmptyDisplayName?: boolean },
): ProfileValidationResult {
  const errors: ProfileFieldErrors = {};

  const rawName = typeof draft.displayName === 'string' ? draft.displayName : '';
  const displayName = rawName.trim();
  if (CTRL_ANY_RE.test(rawName)) {
    errors.displayName = 'Remove line breaks or control characters from your display name.';
  } else if (!displayName && !opts?.allowEmptyDisplayName) {
    errors.displayName = 'Enter a display name (cannot be blank).';
  } else {
    const len = charCount(displayName);
    if (len > MAX_PROFILE_DISPLAY_NAME_CHARS) {
      errors.displayName = `Enter ${MAX_PROFILE_DISPLAY_NAME_CHARS} characters or fewer (currently ${len}).`;
    }
  }

  const rawHandle = typeof draft.handle === 'string' ? draft.handle.trim() : '';
  const handle = rawHandle.startsWith('@') ? rawHandle.slice(1) : rawHandle;
  if (handle) {
    if (handle.includes('--') || !PROFILE_HANDLE_RE.test(handle)) {
      errors.handle = `Use 1–${MAX_PROFILE_HANDLE_BYTES} lowercase letters, numbers, ".", "_", or "-" (start and end with a letter or number; no "--").`;
    }
  }

  const rawTitle = typeof draft.title === 'string' ? draft.title : '';
  const title = rawTitle.trim();
  if (CTRL_ANY_RE.test(rawTitle)) {
    errors.title = 'Remove line breaks or control characters from your role or title.';
  } else {
    const len = charCount(title);
    if (len > MAX_PROFILE_TITLE_CHARS) {
      errors.title = `Enter ${MAX_PROFILE_TITLE_CHARS} characters or fewer (currently ${len}).`;
    }
  }

  const rawBio = typeof draft.bio === 'string' ? draft.bio.replace(/\r\n?/g, '\n') : '';
  const bio = rawBio.trim();
  if (CTRL_EXCEPT_LF_RE.test(rawBio)) {
    errors.bio = 'Remove control characters from your bio.';
  } else {
    const len = charCount(bio);
    if (len > MAX_PROFILE_BIO_CHARS) {
      errors.bio = `Enter ${MAX_PROFILE_BIO_CHARS} characters or fewer (currently ${len}).`;
    }
  }

  const avatar = typeof draft.avatar === 'string' ? draft.avatar.trim() : '';
  if (avatar && !isSafeProfileAvatarPath(avatar)) {
    errors.avatar = 'Upload a PNG, JPEG, WebP, or GIF image stored in this workspace.';
  }

  if (Object.keys(errors).length > 0) return { ok: false, errors };
  return { ok: true, value: { displayName, handle, title, bio, avatar } };
}

/** Validates an avatar image file before uploading it to the Store blob endpoint. */
export function validateAvatarFile(file: Pick<File, 'type' | 'size'>): { readonly ok: true; readonly mime: string } | { readonly ok: false; readonly error: string } {
  const mime = (file.type || '').split(';', 1)[0]!.trim().toLowerCase();
  const normMime = mime === 'image/jpg' ? 'image/jpeg' : mime;
  if (!ALLOWED_PROFILE_AVATAR_MIMES.has(normMime)) {
    return { ok: false, error: 'Choose a PNG, JPEG, WebP, or GIF image.' };
  }
  if (!Number.isFinite(file.size) || file.size <= 0) {
    return { ok: false, error: 'The selected image file is empty.' };
  }
  if (file.size > MAX_PROFILE_AVATAR_UPLOAD_BYTES) {
    return { ok: false, error: 'Choose an image that is 2 MiB or smaller.' };
  }
  return { ok: true, mime: normMime };
}

/** Serializes non-empty normalized profile fields into the canonical wire JSON object, or `null` when empty. */
export function toProfileWirePayload(profile: UserProfileData): Record<string, string> | null {
  const out: Record<string, string> = {};
  for (const [k, wire] of FIELD_TO_WIRE) {
    if (profile[k]) out[wire] = profile[k];
  }
  return Object.keys(out).length > 0 ? out : null;
}

/**
 * Builds the minimal Store commit ops for updating `principal`'s `human:<id>` actor node,
 * preserving existing tags, `owner`, and non-profile body fields on update.
 */
export function buildProfileCommitOps(
  principal: string,
  expectedVersion: number,
  existingTags: readonly string[],
  previous: UserProfileData,
  next: UserProfileData,
): readonly Record<string, unknown>[] | null {
  if (expectedVersion <= 0) {
    const body = toProfileWirePayload(next);
    if (!body) return null;
    return [{
      PutNode: {
        id: principal,
        tags: [...PROFILE_REQUIRED_TAGS],
        owner: principal,
        body,
      },
    }];
  }
  const patch: Record<string, string | null> = {};
  for (const [k, wire] of FIELD_TO_WIRE) {
    if (next[k] !== previous[k]) {
      patch[wire] = next[k] ? next[k] : null;
    }
  }
  if (Object.keys(patch).length === 0) return null;
  const ops: Record<string, unknown>[] = [{
    PatchNode: { id: principal, patch, actor: principal },
  }];
  const lowerTags = new Set(existingTags.map((t) => t.toLowerCase()));
  const missing = PROFILE_REQUIRED_TAGS.filter((t) => !lowerTags.has(t));
  if (missing.length > 0) {
    ops.push({ AddTags: { id: principal, tags: missing, actor: principal } });
  }
  return ops;
}

function makeApiError(message: string, status: number, code?: string): Error & { status: number; code?: string } {
  return Object.assign(new Error(message), { status, ...(code ? { code } : {}) });
}

function readErrorStatus(err: unknown): number {
  return isObj(err) && typeof err['status'] === 'number' ? err['status'] : 0;
}

function readErrorMessage(err: unknown, fallback: string): string {
  if (err instanceof Error && err.message.trim()) return err.message.trim();
  if (isObj(err) && typeof err['message'] === 'string' && err['message'].trim()) return err['message'].trim();
  return fallback;
}

function toAuthorProfile(p: UserProfileData, version?: number): AuthorProfile | null {
  if (!hasSavedProfile(p)) return null;
  return {
    ...(p.displayName ? { displayName: p.displayName } : {}),
    ...(p.handle ? { handle: p.handle } : {}),
    ...(p.title ? { title: p.title } : {}),
    ...(p.bio ? { bio: p.bio } : {}),
    ...(p.avatar ? { avatar: p.avatar } : {}),
    ...(version && version > 0 ? { version } : {}),
  };
}

function extractNodeTags(node: Record<string, unknown>): string[] {
  return Array.isArray(node['tags'])
    ? node['tags'].filter((t): t is string => typeof t === 'string')
    : [];
}

/** Creates a Direct-Store {@link ProfileSettingsApi} enforcing self-only principal checks & CAS. */
export function createDirectProfileSettingsApi(
  client: ImpClient,
  opts?: { readonly getStoreId?: () => string | undefined },
): ProfileSettingsApi {
  const resolve = async (signal?: AbortSignal) => {
    const [ds, dsOps] = await Promise.all([
      import('./direct_store.js'),
      import('./direct_store_ops.js'),
    ]);
    const binding = ds.getDirectStoreBinding(client)
      ?? await ds.resolveDirectStoreBinding(client, { probe: true, basePath: client.baseUrl }, signal);
    if (!binding) throw makeApiError('Direct Store is unavailable for profile settings.', 503, 'E_UNAVAILABLE');
    const storeId = opts?.getStoreId?.()?.trim() || undefined;
    return { ds, dsOps, binding, storeId };
  };

  const readNode = async (
    ds: typeof import('./direct_store.js'),
    binding: import('./direct_store.js').DirectStoreBinding,
    principal: string,
    writable: boolean,
    storeId: string | undefined,
    signal?: AbortSignal,
  ): Promise<UserProfileSnapshot> => {
    const rd = await ds.directStoreRead<Record<string, unknown>>(
      client,
      binding,
      { Node: { id: principal } },
      {
        max_body_bytes: PROFILE_NODE_MAX_BODY_BYTES,
        ...(storeId ? { storeId } : {}),
        ...(signal ? { signal } : {}),
      },
    );
    const node = isObj(rd.result['Node']) && rd.result['Node']['deleted'] !== true ? rd.result['Node'] : null;
    if (!node) {
      return { principal, version: 0, tags: [], writable, profile: EMPTY_USER_PROFILE };
    }
    const version = typeof node['version'] === 'number' && Number.isSafeInteger(node['version']) && node['version'] > 0
      ? node['version']
      : 0;
    return {
      principal,
      version,
      tags: extractNodeTags(node),
      writable,
      profile: parseProfileBody(node['body']),
    };
  };

  return {
    async load(signal) {
      const { ds, dsOps, binding, storeId } = await resolve(signal);
      const auth = await dsOps.resolveDirectHumanAuth(client, binding, storeId, signal);
      if (!auth) throw makeApiError('Sign in as a human user to view or edit your profile.', 401, 'E_UNAUTHORIZED');
      return readNode(ds, binding, auth.principal, !auth.readOnly, storeId, signal);
    },
    async save(input, signal) {
      const checked = validateProfileDraft(input.profile, {
        ...(input.allowEmptyDisplayName ? { allowEmptyDisplayName: true } : {}),
      });
      if (!checked.ok) {
        const first = Object.values(checked.errors).find(Boolean) ?? 'Check your profile fields and try again.';
        throw makeApiError(first, 400, 'E_VALIDATION');
      }
      const { ds, dsOps, binding, storeId } = await resolve(signal);
      const auth = await dsOps.resolveDirectHumanAuth(client, binding, storeId, signal);
      if (!auth) throw makeApiError('Sign in to update your profile.', 401, 'E_UNAUTHORIZED');
      if (auth.principal !== input.principal) {
        throw makeApiError('You can only edit your own profile.', 403, 'E_PERMISSION_DENIED');
      }
      if (auth.readOnly) {
        throw makeApiError('This session is read-only and cannot update your profile.', 403, 'E_PERMISSION_DENIED');
      }
      const ops = buildProfileCommitOps(
        auth.principal,
        input.expectedVersion,
        input.tags,
        input.previous,
        checked.value,
      );
      if (!ops) {
        return {
          principal: auth.principal,
          version: input.expectedVersion,
          tags: input.tags,
          writable: true,
          profile: checked.value,
        };
      }
      const res = await dsOps.directStoreCommit(client, binding, {
        preconditions: [{ NodeVersion: { id: auth.principal, expected: input.expectedVersion } }],
        ops,
        ...(storeId ? { storeId } : {}),
        ...(signal ? { signal } : {}),
      });
      if (!res.ok) {
        const msg = res.status === 409
          ? 'Your profile changed elsewhere. Reload the latest version or retry to overwrite.'
          : res.status === 403
            ? 'Permission denied: you can only edit your own profile.'
            : (res.message || `Could not save profile (${res.status || 'error'}).`);
        throw makeApiError(msg, res.status, res.code);
      }
      let nextVer = 0;
      let nextTags: string[] | null = null;
      if (Array.isArray(res.nodes)) {
        for (const raw of res.nodes) {
          if (!isObj(raw) || raw['id'] !== auth.principal) continue;
          const v = typeof raw['version'] === 'number' && Number.isSafeInteger(raw['version']) ? raw['version'] : 0;
          if (v >= nextVer) {
            nextVer = v;
            nextTags = extractNodeTags(raw);
          }
        }
      }
      if (nextVer <= 0) {
        return readNode(ds, binding, auth.principal, true, storeId, signal);
      }
      const mergedTags = nextTags ?? Array.from(new Set([...input.tags, ...PROFILE_REQUIRED_TAGS]));
      return {
        principal: auth.principal,
        version: nextVer,
        tags: mergedTags,
        writable: true,
        profile: checked.value,
      };
    },
    async uploadAvatar(file, signal) {
      const check = validateAvatarFile(file);
      if (!check.ok) throw makeApiError(check.error, 400, 'E_VALIDATION');
      const { ds, dsOps, binding, storeId } = await resolve(signal);
      const auth = await dsOps.resolveDirectHumanAuth(client, binding, storeId, signal);
      if (!auth) throw makeApiError('Sign in to upload a profile photo.', 401, 'E_UNAUTHORIZED');
      if (auth.readOnly) {
        throw makeApiError('This session is read-only and cannot upload a profile photo.', 403, 'E_PERMISSION_DENIED');
      }
      const uploaded = await dsOps.uploadBlobDirect(client, binding, file, {
        contentType: check.mime,
        ...(storeId ? { storeId } : {}),
        ...(signal ? { signal } : {}),
      });
      const sha = uploaded.sha256.trim().toLowerCase();
      if (!SHA256_HEX_RE.test(sha)) {
        throw makeApiError('Server returned an invalid photo identifier.', 502, 'E_BAD_BLOB');
      }
      const { renderBase } = ds.resolveStoreEntry(binding, storeId);
      const candidate = `${renderBase}/api/v1/blobs/${sha}`;
      return isSafeProfileAvatarPath(candidate) ? candidate : `/api/v1/blobs/${sha}`;
    },
  };
}

const PROFILE_STYLES = `@layer widgets{
.imp-wb-profile{display:flex;flex-direction:column;gap:var(--imp-space-3);inline-size:100%;min-inline-size:0;padding-block:var(--imp-space-2) var(--imp-space-3);container-type:inline-size;container-name:imp-wb-profile;box-sizing:border-box}
.imp-wb-profile-loading{margin:0;font-size:var(--imp-fs-sm);color:var(--imp-fg-muted);padding-block:var(--imp-space-2)}
.imp-wb-profile-head{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:var(--imp-space-3);padding-block-end:var(--imp-space-3);border-block-end:var(--imp-border-width) solid var(--imp-border-subtle);min-inline-size:0}
.imp-wb-profile-id{display:flex;align-items:center;gap:var(--imp-space-3);flex:1 1 14rem;min-inline-size:0}
.imp-wb-profile-id > imp-avatar{flex:0 0 auto}
.imp-wb-profile-id-text{display:flex;flex-direction:column;gap:var(--imp-space-0h);min-inline-size:0;flex:1 1 auto}
.imp-wb-profile-name{font-size:var(--imp-fs-md);font-weight:var(--imp-fw-semibold);color:var(--imp-fg);line-height:var(--imp-lh-tight);overflow-wrap:anywhere;min-inline-size:0}
.imp-wb-profile-meta{font-size:var(--imp-fs-xs);color:var(--imp-fg-muted);overflow-wrap:anywhere;min-inline-size:0}
.imp-wb-profile-principal-row{display:flex;align-items:center;flex-wrap:wrap;gap:var(--imp-space-1);min-inline-size:0;font-size:var(--imp-fs-2xs);color:var(--imp-fg-subtle)}
.imp-wb-profile-principal{font-family:var(--imp-font-mono);font-size:var(--imp-fs-2xs);color:var(--imp-fg-muted);background:var(--imp-surface-3);padding-inline:var(--imp-space-1);padding-block:1px;border-radius:var(--imp-radius-xs);direction:ltr;unicode-bidi:isolate;overflow-wrap:anywhere;min-inline-size:0}
.imp-wb-profile-photo-actions{display:flex;flex-wrap:wrap;align-items:center;gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-profile-form{display:flex;flex-direction:column;gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-profile-grid{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:var(--imp-space-3);min-inline-size:0}
.imp-wb-profile-form imp-field,.imp-wb-profile-form imp-input,.imp-wb-profile-form imp-textarea{inline-size:100%;min-inline-size:0;max-inline-size:100%}
.imp-wb-profile-footer{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:var(--imp-space-2);padding-block-start:var(--imp-space-1);min-inline-size:0}
.imp-wb-profile-status{font-size:var(--imp-fs-xs);color:var(--imp-fg-muted);min-inline-size:0}
.imp-wb-profile-btns{display:flex;flex-wrap:wrap;align-items:center;gap:var(--imp-space-2);margin-inline-start:auto;min-inline-size:0}
.imp-wb-profile-notice-actions{display:flex;flex-wrap:wrap;align-items:center;gap:var(--imp-space-2)}
.imp-wb-profile-compact{gap:var(--imp-space-2);padding-block:0}
.imp-wb-profile-compact [hidden]:not([hidden="until-found"]){display:none}
.imp-wb-profile-compact-title{font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-semibold);color:var(--imp-fg);line-height:var(--imp-lh-tight)}
.imp-wb-profile-compact-row{display:flex;align-items:flex-start;gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-profile-compact-row > imp-avatar{flex:0 0 auto;margin-block-start:calc(var(--imp-fs-xs) * 1.4 + var(--imp-space-1))}
.imp-wb-profile-compact-row > imp-field{flex:1 1 auto;min-inline-size:0;max-inline-size:100%}
.imp-wb-profile-compact-row imp-input{inline-size:100%;min-inline-size:0;max-inline-size:100%}
.imp-wb-profile-compact-toggle{align-self:flex-start}
.imp-wb-profile-compact-details{gap:var(--imp-space-2);padding-block-start:var(--imp-space-1)}
.imp-wb-profile-compact-note{margin:0;font-size:var(--imp-fs-2xs);color:var(--imp-fg-muted);overflow-wrap:anywhere;min-inline-size:0}
.imp-wb-profile-compact-note[data-tone="danger"]{color:var(--imp-danger)}
@container imp-wb-profile (max-inline-size: 40rem){
  .imp-wb-profile-grid{grid-template-columns:minmax(0,1fr)}
  .imp-wb-profile-photo-actions{inline-size:100%}
}
@media (any-pointer: coarse){
  .imp-wb-profile imp-button{min-block-size:var(--imp-touch-min);min-inline-size:var(--imp-touch-min)}
  .imp-wb-profile imp-input input{min-block-size:var(--imp-touch-min)}
}
}`;

const styledDocs = new WeakSet<Document>();

function ensureProfileStyles(doc: Document): void {
  if (styledDocs.has(doc)) return;
  const Ctor = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
  if (!Ctor || !Array.isArray(doc.adoptedStyleSheets)) return;
  try {
    const sh = new Ctor();
    sh.replaceSync(PROFILE_STYLES);
    doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, sh];
    styledDocs.add(doc);
  } catch {
    /* ignore non-browser DOM shims */
  }
}

function makeIcon(doc: Document, name: string): ImpIcon {
  const ic = doc.createElement('imp-icon') as ImpIcon;
  ic.setAttribute('name', name);
  ic.setAttribute('aria-hidden', 'true');
  return ic;
}

function makeBtn(
  doc: Document,
  label: string,
  variant: ImpButton['variant'],
  action: string,
  onClick: () => void,
  signal: AbortSignal,
): ImpButton {
  const b = doc.createElement('imp-button') as ImpButton;
  b.variant = variant;
  b.size = 'sm';
  b.type = 'button';
  b.dataset['action'] = action;
  b.textContent = label;
  b.addEventListener('click', (ev) => {
    ev.preventDefault();
    if (!b.disabled && !signal.aborted) onClick();
  }, { signal });
  return b;
}

function barePrincipal(principal: string): string {
  return principal.replace(/^human:/i, '').trim();
}

/** Mounts the lazy Settings -> Profile editor inside `host`. */
export function mountProfileSettings(
  host: HTMLElement,
  opts: MountProfileSettingsOptions,
): MountedProfileSettings {
  const doc = host.ownerDocument;
  defineAvatar();
  defineButton();
  defineCallout();
  defineField();
  defineIcon();
  defineInput();
  defineTextarea();
  ensureProfileStyles(doc);

  const ac = new AbortController();
  const onParentAbort = (): void => ac.abort();
  if (opts.signal.aborted) ac.abort();
  else opts.signal.addEventListener('abort', onParentAbort, { once: true });
  const sig = ac.signal;
  const toasts = createWorkingToasts(doc, sig, opts.notify);

  let snap: UserProfileSnapshot | null = null;
  let draft: UserProfileData = { ...EMPTY_USER_PROFILE };
  let errors: ProfileFieldErrors = {};
  let loading = false;
  let loadedOnce = false;
  let saving = false;
  let uploading = false;
  let loadGen = 0;
  let statusText = '';
  let noticeState: {
    readonly tone: CalloutTone;
    readonly text: string;
    readonly kind: 'load' | 'save' | 'conflict' | 'upload' | 'info';
  } | null = null;

  const root = doc.createElement('div');
  root.className = 'imp-wb-profile';
  root.dataset['part'] = 'profile-root';

  const loadingEl = doc.createElement('p');
  loadingEl.className = 'imp-wb-profile-loading';
  loadingEl.dataset['part'] = 'profile-loading';
  loadingEl.textContent = 'Loading profile…';
  loadingEl.hidden = true;

  const notice = doc.createElement('imp-callout') as ImpCallout;
  notice.dataset['part'] = 'profile-notice';
  notice.hidden = true;
  const noticeText = doc.createElement('span');
  noticeText.dataset['profileNoticeText'] = '1';
  const noticeActions = doc.createElement('div');
  noticeActions.className = 'imp-wb-profile-notice-actions';
  noticeActions.dataset['slot'] = 'actions';
  const noticeReloadBtn = makeBtn(doc, 'Reload', 'ghost', 'profile-reload', () => {
    void loadProfile(true);
  }, sig);
  const noticeRetryBtn = makeBtn(doc, 'Retry', 'outline', 'profile-retry', () => {
    if (noticeState?.kind === 'load') void loadProfile(true);
    else if (noticeState?.kind === 'conflict') void submitSave(true);
    else if (noticeState?.kind === 'save') void submitSave(false);
  }, sig);
  noticeActions.append(noticeReloadBtn, noticeRetryBtn);
  notice.append(noticeText, noticeActions);

  // Identity header: live avatar + name/meta + read-only principal ID + photo controls.
  const head = doc.createElement('div');
  head.className = 'imp-wb-profile-head';
  head.dataset['part'] = 'profile-head';
  head.hidden = true;

  const idWrap = doc.createElement('div');
  idWrap.className = 'imp-wb-profile-id';
  const avatarEl = doc.createElement('imp-avatar') as ImpAvatar;
  avatarEl.size = 'lg';
  avatarEl.dataset['part'] = 'profile-avatar';

  const idText = doc.createElement('div');
  idText.className = 'imp-wb-profile-id-text';
  const previewName = doc.createElement('div');
  previewName.className = 'imp-wb-profile-name';
  previewName.dataset['part'] = 'profile-preview-name';
  const previewMeta = doc.createElement('div');
  previewMeta.className = 'imp-wb-profile-meta';
  previewMeta.dataset['part'] = 'profile-preview-meta';
  previewMeta.hidden = true;

  const principalRow = doc.createElement('div');
  principalRow.className = 'imp-wb-profile-principal-row';
  const principalLbl = doc.createElement('span');
  principalLbl.textContent = 'Principal ID';
  const principalCode = doc.createElement('code');
  principalCode.className = 'imp-wb-profile-principal';
  principalCode.dataset['part'] = 'profile-principal';
  const copyBtn = doc.createElement('imp-button') as ImpButton;
  copyBtn.variant = 'ghost';
  copyBtn.size = 'sm';
  copyBtn.type = 'button';
  copyBtn.iconOnly = true;
  copyBtn.dataset['action'] = 'profile-copy-principal';
  copyBtn.setAttribute('aria-label', 'Copy principal ID');
  copyBtn.title = 'Copy principal ID';
  copyBtn.appendChild(makeIcon(doc, 'copy'));
  principalRow.append(principalLbl, principalCode, copyBtn);
  idText.append(previewName, previewMeta, principalRow);
  idWrap.append(avatarEl, idText);

  const photoActions = doc.createElement('div');
  photoActions.className = 'imp-wb-profile-photo-actions';
  const fileInput = doc.createElement('input');
  fileInput.type = 'file';
  fileInput.accept = 'image/png,image/jpeg,image/webp,image/gif';
  fileInput.hidden = true;
  fileInput.tabIndex = -1;
  fileInput.dataset['part'] = 'profile-avatar-input';
  fileInput.setAttribute('aria-label', 'Choose profile photo');
  const uploadBtn = makeBtn(doc, 'Upload photo', 'outline', 'profile-upload-avatar', () => {
    fileInput.value = '';
    fileInput.click();
  }, sig);
  const removePhotoBtn = makeBtn(doc, 'Remove photo', 'ghost', 'profile-remove-avatar', () => {
    draft = { ...draft, avatar: '' };
    delete errors.avatar;
    statusText = '';
    if (noticeState?.kind === 'upload') noticeState = null;
    render();
  }, sig);
  photoActions.append(uploadBtn, removePhotoBtn, fileInput);
  photoActions.hidden = !opts.api.uploadAvatar;
  head.append(idWrap, photoActions);

  // Editable form fields.
  const form = doc.createElement('form');
  form.className = 'imp-wb-profile-form';
  form.noValidate = true;
  form.dataset['part'] = 'profile-form';
  form.hidden = true;

  const mkTextField = (
    key: 'displayName' | 'handle' | 'title',
    cfg: {
      readonly label: string;
      readonly name: string;
      readonly hint: string;
      readonly placeholder: string;
      readonly autocomplete: string;
      readonly required?: boolean;
      readonly spellcheck?: boolean;
    },
  ): { readonly field: ImpField; readonly input: ImpInput } => {
    const field = doc.createElement('imp-field') as ImpField;
    field.label = cfg.label;
    field.hint = cfg.hint;
    if (cfg.required) field.required = true;
    field.dataset['field'] = cfg.name;
    const input = doc.createElement('imp-input') as ImpInput;
    input.type = 'text';
    input.name = cfg.name;
    input.placeholder = cfg.placeholder;
    if (cfg.required) input.required = true;
    input.setAttribute('autocomplete', cfg.autocomplete);
    input.setAttribute('enterkeyhint', 'next');
    if (cfg.spellcheck === false) input.setAttribute('spellcheck', 'false');
    input.dataset['profileInput'] = cfg.name;
    const onInput = (): void => {
      const nextVal = input.value;
      if (draft[key] === nextVal) return;
      draft = { ...draft, [key]: nextVal };
      statusText = '';
      if (errors[key]) revalidateField(key);
      render();
    };
    input.addEventListener('input', onInput, { signal: sig });
    input.addEventListener('imp-input', onInput, { signal: sig });
    input.addEventListener('focusout', () => {
      if (key === 'displayName' && !isDirty() && !draft.displayName.trim()) return;
      revalidateField(key);
      render();
    }, { signal: sig });
    field.appendChild(input);
    return { field, input };
  };

  const nameCtl = mkTextField('displayName', {
    label: 'Display name',
    name: 'display_name',
    hint: `Shown in Chat, threads, and your profile (up to ${MAX_PROFILE_DISPLAY_NAME_CHARS} characters).`,
    placeholder: 'Your name',
    autocomplete: 'name',
    required: true,
  });
  const handleCtl = mkTextField('handle', {
    label: 'Username',
    name: 'handle',
    hint: 'Optional handle shown on your profile. Does not change your principal ID.',
    placeholder: 'e.g. alex.r',
    autocomplete: 'username',
    spellcheck: false,
  });
  const titleCtl = mkTextField('title', {
    label: 'Role or title',
    name: 'title',
    hint: `Optional, up to ${MAX_PROFILE_TITLE_CHARS} characters.`,
    placeholder: 'e.g. Staff Engineer',
    autocomplete: 'organization-title',
  });

  const bioField = doc.createElement('imp-field') as ImpField;
  bioField.label = 'Bio';
  bioField.hint = `Optional short bio, up to ${MAX_PROFILE_BIO_CHARS} characters.`;
  bioField.dataset['field'] = 'bio';
  const bioInput = doc.createElement('imp-textarea') as ImpTextarea;
  bioInput.name = 'bio';
  bioInput.rows = 3;
  bioInput.setAttribute('auto-resize', 'true');
  bioInput.setAttribute('max-rows', '6');
  bioInput.placeholder = 'A short note about you';
  bioInput.dataset['profileInput'] = 'bio';
  const onBioInput = (): void => {
    const nextVal = bioInput.value;
    if (draft.bio === nextVal) return;
    draft = { ...draft, bio: nextVal };
    statusText = '';
    if (errors.bio) revalidateField('bio');
    render();
  };
  bioInput.addEventListener('input', onBioInput, { signal: sig });
  bioInput.addEventListener('imp-input', onBioInput, { signal: sig });
  bioInput.addEventListener('focusout', () => {
    revalidateField('bio');
    render();
  }, { signal: sig });
  bioField.appendChild(bioInput);

  const grid = doc.createElement('div');
  grid.className = 'imp-wb-profile-grid';
  grid.append(nameCtl.field, handleCtl.field);

  const footer = doc.createElement('div');
  footer.className = 'imp-wb-profile-footer';
  footer.dataset['part'] = 'profile-actions';
  const statusEl = doc.createElement('span');
  statusEl.className = 'imp-wb-profile-status';
  statusEl.dataset['part'] = 'profile-status';
  statusEl.setAttribute('role', 'status');
  statusEl.setAttribute('aria-live', 'polite');

  const btns = doc.createElement('div');
  btns.className = 'imp-wb-profile-btns';
  const resetDefaultBtn = makeBtn(doc, 'Reset to default', 'ghost', 'profile-reset-default', () => {
    void commitProfile(EMPTY_USER_PROFILE, {
      allowEmptyDisplayName: true,
      workingLabel: 'Resetting profile…',
      doneLabel: 'Profile reset to default',
      statusDone: 'Reset to default',
      allowUndo: true,
    });
  }, sig);
  const discardBtn = makeBtn(doc, 'Discard', 'ghost', 'profile-discard', () => {
    if (!snap) return;
    draft = { ...snap.profile };
    errors = {};
    statusText = '';
    if (noticeState && noticeState.kind !== 'info') noticeState = null;
    syncInputsFromDraft(true);
    render();
  }, sig);
  const saveBtn = makeBtn(doc, 'Save profile', 'primary', 'profile-save', () => {
    void submitSave(false);
  }, sig);
  btns.append(resetDefaultBtn, discardBtn, saveBtn);
  footer.append(statusEl, btns);
  form.append(grid, titleCtl.field, bioField, footer);

  form.addEventListener('submit', (ev) => {
    ev.preventDefault();
    if (!saveBtn.disabled && !sig.aborted) void submitSave(false);
  }, { signal: sig });

  fileInput.addEventListener('change', () => {
    const file = fileInput.files?.[0];
    fileInput.value = '';
    if (!file || !opts.api.uploadAvatar || sig.aborted || uploading || saving) return;
    void handleAvatarUpload(file);
  }, { signal: sig });

  root.append(loadingEl, notice, head, form);
  host.replaceChildren(root);

  const isOffline = (): boolean => opts.isOffline?.() === true;
  const ownerAliasFor = (principal: string): string | undefined =>
    principal === 'human:owner' ? (opts.getViewer?.() ?? '') : undefined;
  const fallbackName = (): string => {
    const viewer = (opts.getViewer?.() ?? '').trim();
    if (viewer && (!snap || snap.principal === 'human:owner' || barePrincipal(snap.principal) === viewer)) {
      return viewer;
    }
    return snap ? (barePrincipal(snap.principal) || 'user') : (viewer || 'user');
  };
  const isDirty = (): boolean => Boolean(snap && !sameProfileData(draft, snap.profile));

  const syncInputsFromDraft = (force = false): void => {
    const active = doc.activeElement;
    if (force || (active !== nameCtl.input && active !== nameCtl.input.inputElement)) {
      if (nameCtl.input.value !== draft.displayName) nameCtl.input.value = draft.displayName;
    }
    if (force || (active !== handleCtl.input && active !== handleCtl.input.inputElement)) {
      if (handleCtl.input.value !== draft.handle) handleCtl.input.value = draft.handle;
    }
    if (force || (active !== titleCtl.input && active !== titleCtl.input.inputElement)) {
      if (titleCtl.input.value !== draft.title) titleCtl.input.value = draft.title;
    }
    if (force || (active !== bioInput && active !== bioInput.textareaElement)) {
      if (bioInput.value !== draft.bio) bioInput.value = draft.bio;
    }
  };

  const readDraftFromInputs = (): void => {
    draft = {
      ...draft,
      displayName: nameCtl.input.value,
      handle: handleCtl.input.value,
      title: titleCtl.input.value,
      bio: bioInput.value,
    };
  };

  const revalidateField = (key: ProfileFieldKey): void => {
    const res = validateProfileDraft(draft);
    const nextErr = res.ok ? undefined : res.errors[key];
    if (nextErr) errors = { ...errors, [key]: nextErr };
    else if (errors[key]) {
      const copy = { ...errors };
      delete copy[key];
      errors = copy;
    }
  };

  const focusFirstInvalid = (): void => {
    const order: readonly (readonly [ProfileFieldKey, HTMLElement | null])[] = [
      ['displayName', nameCtl.input.inputElement ?? nameCtl.input],
      ['handle', handleCtl.input.inputElement ?? handleCtl.input],
      ['title', titleCtl.input.inputElement ?? titleCtl.input],
      ['bio', bioInput.textareaElement ?? bioInput],
    ];
    for (const [k, el] of order) {
      if (errors[k] && el && typeof el.focus === 'function') {
        el.focus();
        return;
      }
    }
  };

  const emitCue = (displayName: string): void => {
    opts.onCues?.(displayName ? { status: displayName } : {});
  };

  const render = (): void => {
    if (sig.aborted) return;
    const offline = isOffline();
    const ready = snap !== null;
    loadingEl.hidden = !(loading && !ready);
    head.hidden = !ready;
    form.hidden = !ready;

    let activeNotice = noticeState;
    if (!activeNotice && ready && !snap!.writable) {
      activeNotice = {
        tone: 'info',
        text: 'Your profile is read-only for this session (guest or read-only device).',
        kind: 'info',
      };
    } else if (!activeNotice && offline) {
      activeNotice = {
        tone: 'warning',
        text: 'You are offline. Reconnect to save profile changes.',
        kind: 'info',
      };
    }
    if (activeNotice) {
      notice.tone = activeNotice.tone;
      if (noticeText.textContent !== activeNotice.text) noticeText.textContent = activeNotice.text;
      const showReload = activeNotice.kind === 'conflict';
      const showRetry = activeNotice.kind === 'load' || activeNotice.kind === 'save' || activeNotice.kind === 'conflict';
      noticeReloadBtn.hidden = !showReload;
      noticeRetryBtn.hidden = !showRetry;
      noticeRetryBtn.disabled = saving || loading || offline;
      noticeReloadBtn.disabled = saving || loading || offline;
      noticeActions.hidden = !showReload && !showRetry;
      notice.hidden = false;
    } else {
      notice.hidden = true;
    }

    if (!ready) {
      opts.onLayout?.();
      return;
    }

    const cur = snap!;
    const shownName = draft.displayName.trim() || fallbackName();
    if (avatarEl.name !== shownName) avatarEl.name = shownName;
    const safeAv = draft.avatar && isSafeProfileAvatarPath(draft.avatar) ? draft.avatar : '';
    if (avatarEl.src !== safeAv) avatarEl.src = safeAv;
    if (previewName.textContent !== shownName) previewName.textContent = shownName;

    const cleanHandle = draft.handle.trim().replace(/^@/, '');
    const metaParts = [cleanHandle ? `@${cleanHandle}` : '', draft.title.trim()].filter(Boolean);
    const metaStr = metaParts.join(' · ');
    previewMeta.hidden = !metaStr;
    if (previewMeta.textContent !== metaStr) previewMeta.textContent = metaStr;

    if (principalCode.textContent !== cur.principal) {
      principalCode.textContent = cur.principal;
      principalCode.title = cur.principal;
    }
    if (copyBtn.copy !== cur.principal) copyBtn.copy = cur.principal;

    const locked = !cur.writable || saving || uploading;
    const dirty = isDirty();
    const savedAny = hasSavedProfile(cur.profile);

    const applyField = (field: ImpField, ctl: ImpInput | ImpTextarea, err: string | undefined): void => {
      const msg = err ?? '';
      if (field.error !== msg) field.error = msg;
      if (ctl.invalid !== Boolean(msg)) ctl.invalid = Boolean(msg);
      if (ctl.disabled !== locked) ctl.disabled = locked;
    };
    applyField(nameCtl.field, nameCtl.input, errors.displayName);
    applyField(handleCtl.field, handleCtl.input, errors.handle);
    applyField(titleCtl.field, titleCtl.input, errors.title);
    applyField(bioField, bioInput, errors.bio);

    uploadBtn.disabled = locked || offline;
    uploadBtn.loading = uploading;
    removePhotoBtn.hidden = !draft.avatar;
    removePhotoBtn.disabled = locked;

    discardBtn.hidden = !dirty;
    discardBtn.disabled = locked;
    resetDefaultBtn.hidden = dirty || !savedAny || !cur.writable;
    resetDefaultBtn.disabled = locked || offline;
    saveBtn.loading = saving;
    saveBtn.disabled = locked || offline || !dirty;

    const wantStatus = saving
      ? 'Saving…'
      : uploading
        ? 'Uploading photo…'
        : dirty
          ? 'Unsaved changes'
          : statusText;
    if (statusEl.textContent !== wantStatus) statusEl.textContent = wantStatus;
    opts.onLayout?.();
  };

  async function loadProfile(replaceDraft: boolean): Promise<void> {
    if (sig.aborted || loading) return;
    const gen = ++loadGen;
    loading = true;
    if (noticeState?.kind === 'load') noticeState = null;
    render();
    try {
      const next = await opts.api.load(sig);
      if (sig.aborted || gen !== loadGen) return;
      const keepDraft = !replaceDraft && snap !== null && isDirty();
      snap = next;
      loadedOnce = true;
      if (!keepDraft) {
        draft = { ...next.profile };
        errors = {};
        syncInputsFromDraft(true);
      }
      if (noticeState && (noticeState.kind === 'load' || (replaceDraft && noticeState.kind === 'conflict'))) {
        noticeState = null;
      }
      emitCue(next.profile.displayName);
    } catch (err) {
      if (sig.aborted || gen !== loadGen) return;
      noticeState = {
        tone: 'danger',
        text: readErrorMessage(err, 'Could not load your profile.'),
        kind: 'load',
      };
    } finally {
      if (gen === loadGen) {
        loading = false;
        render();
      }
    }
  }

  async function handleAvatarUpload(file: File): Promise<void> {
    const check = validateAvatarFile(file);
    if (!check.ok) {
      noticeState = { tone: 'danger', text: check.error, kind: 'upload' };
      render();
      return;
    }
    if (isOffline()) {
      noticeState = { tone: 'warning', text: 'Reconnect to upload a profile photo.', kind: 'upload' };
      render();
      return;
    }
    const gen = loadGen;
    uploading = true;
    noticeState = null;
    render();
    try {
      const url = await opts.api.uploadAvatar!(file, sig);
      if (sig.aborted || gen !== loadGen) return;
      if (!isSafeProfileAvatarPath(url)) {
        throw makeApiError('Uploaded photo URL was rejected.', 400, 'E_VALIDATION');
      }
      draft = { ...draft, avatar: url };
      delete errors.avatar;
      statusText = '';
    } catch (err) {
      if (sig.aborted || gen !== loadGen) return;
      noticeState = {
        tone: 'danger',
        text: readErrorMessage(err, 'Could not upload profile photo.'),
        kind: 'upload',
      };
    } finally {
      if (gen === loadGen) {
        uploading = false;
        render();
      }
    }
  }

  async function commitProfile(
    target: UserProfileData,
    cfg: {
      readonly allowEmptyDisplayName?: boolean;
      readonly refreshBaseFirst?: boolean;
      readonly workingLabel: string;
      readonly doneLabel: string;
      readonly statusDone: string;
      readonly allowUndo: boolean;
    },
  ): Promise<void> {
    if (!snap || saving || uploading || sig.aborted || !snap.writable) return;
    if (isOffline()) {
      toasts.emit({ title: 'Offline — reconnect to save your profile.', tone: 'warn' });
      render();
      return;
    }
    const gen = loadGen;
    const prevSnap = snap;
    const alias = ownerAliasFor(prevSnap.principal);
    const clearIfStale = (): boolean => {
      if (!sig.aborted && gen === loadGen) return false;
      setDocumentAuthorProfileOverride(doc, prevSnap.principal, undefined);
      return true;
    };
    saving = true;
    noticeState = null;
    statusText = '';
    // 0 ms optimistic update across Settings header cue and every mounted <imp-message>.
    setDocumentAuthorProfileOverride(doc, prevSnap.principal, toAuthorProfile(target), Number.POSITIVE_INFINITY, alias);
    emitCue(target.displayName);
    const wt = toasts.open(cfg.workingLabel);
    render();
    try {
      let base = prevSnap;
      if (cfg.refreshBaseFirst) {
        base = await opts.api.load(sig);
        if (clearIfStale()) return;
      }
      const saved = await opts.api.save({
        principal: base.principal,
        expectedVersion: base.version,
        tags: base.tags,
        previous: base.profile,
        profile: target,
        ...(cfg.allowEmptyDisplayName ? { allowEmptyDisplayName: true } : {}),
      }, sig);
      if (clearIfStale()) return;
      snap = saved;
      draft = { ...saved.profile };
      errors = {};
      statusText = cfg.statusDone;
      syncInputsFromDraft(true);
      setDocumentAuthorProfileOverride(
        doc,
        saved.principal,
        saved.version > 0 ? toAuthorProfile(saved.profile, saved.version) : undefined,
        saved.version > 0 ? saved.version : 0,
        alias,
      );
      emitCue(saved.profile.displayName);
      const canUndo = cfg.allowUndo && !sameProfileData(prevSnap.profile, saved.profile);
      toasts.settle(wt, {
        title: cfg.doneLabel,
        tone: 'ok',
        ...(canUndo ? {
          undo: () => commitProfile(prevSnap.profile, {
            allowEmptyDisplayName: true,
            workingLabel: 'Restoring profile…',
            doneLabel: 'Profile restored',
            statusDone: 'Restored',
            allowUndo: false,
          }),
        } : {}),
      });
    } catch (err) {
      if (clearIfStale()) return;
      const status = readErrorStatus(err);
      // Roll back optimistic display while preserving the user's typed draft.
      setDocumentAuthorProfileOverride(
        doc,
        prevSnap.principal,
        status !== 409 && prevSnap.version > 0 ? toAuthorProfile(prevSnap.profile, prevSnap.version) : undefined,
        status !== 409 && prevSnap.version > 0 ? prevSnap.version : 0,
        alias,
      );
      emitCue(prevSnap.profile.displayName);
      const msg = readErrorMessage(err, 'Could not save profile.');
      noticeState = {
        tone: 'danger',
        text: msg,
        kind: status === 409 ? 'conflict' : 'save',
      };
      toasts.settle(wt, { title: 'Could not save profile', description: msg, tone: 'danger' });
    } finally {
      if (gen === loadGen) {
        saving = false;
        render();
      }
    }
  }

  async function submitSave(refreshBaseFirst: boolean): Promise<void> {
    if (!snap || saving || uploading || sig.aborted) return;
    readDraftFromInputs();
    const checked = validateProfileDraft(draft);
    if (!checked.ok) {
      errors = checked.errors;
      if (checked.errors.avatar) {
        noticeState = { tone: 'danger', text: checked.errors.avatar, kind: 'upload' };
      }
      render();
      focusFirstInvalid();
      return;
    }
    errors = {};
    await commitProfile(checked.value, {
      refreshBaseFirst,
      workingLabel: 'Saving profile…',
      doneLabel: 'Profile saved',
      statusDone: 'Saved',
      allowUndo: true,
    });
  }

  // Adopt newer live SSE profile updates only when idle, clean, and unfocused.
  watchDocumentAuthorProfiles(doc, () => {
    if (!snap || saving || uploading || loading || isDirty() || sig.aborted) return;
    if (doc.activeElement && form.contains(doc.activeElement)) return;
    const live = resolveMessageAuthorProfile(doc, snap.principal);
    if (!live || !live.version || live.version <= snap.version) return;
    const nextProf: UserProfileData = {
      displayName: live.displayName ?? '',
      handle: live.handle ?? '',
      title: live.title ?? '',
      bio: live.bio ?? '',
      avatar: live.avatar ?? '',
    };
    snap = { ...snap, version: live.version, profile: nextProf };
    draft = { ...nextProf };
    syncInputsFromDraft(false);
    emitCue(nextProf.displayName);
    render();
  }, sig);

  return {
    sync(open: boolean): void {
      if (sig.aborted) return;
      if (!open) {
        if (!loadedOnce && noticeState?.kind === 'load') noticeState = null;
        return;
      }
      if (!loadedOnce && !loading && noticeState?.kind !== 'load') {
        void loadProfile(false);
      } else {
        render();
      }
    },
    refresh(): Promise<void> {
      return loadProfile(false);
    },
    reset(): void {
      loadGen += 1;
      snap = null;
      draft = { ...EMPTY_USER_PROFILE };
      errors = {};
      loading = false;
      loadedOnce = false;
      saving = false;
      uploading = false;
      statusText = '';
      noticeState = null;
      syncInputsFromDraft(true);
      emitCue('');
      render();
    },
    dispose(): void {
      opts.signal.removeEventListener('abort', onParentAbort);
      ac.abort();
      toasts.clear();
      host.replaceChildren();
    },
  };
}

/** Publishes a saved `human:<id>` profile snapshot into the document-scoped live author registry. */
export function applySavedProfileToDocument(
  doc: Document,
  snap: UserProfileSnapshot,
  ownerAlias?: string,
): void {
  const alias = snap.principal === 'human:owner' ? ownerAlias : undefined;
  setDocumentAuthorProfileOverride(
    doc,
    snap.principal,
    snap.version > 0 ? toAuthorProfile(snap.profile, snap.version) : undefined,
    snap.version > 0 ? snap.version : 0,
    alias,
  );
}

/** Options controlling CAS base, merge behavior, and live document propagation for {@link saveSignupProfile}. */
export interface SaveSignupProfileOptions {
  readonly base?: UserProfileSnapshot | null;
  readonly mergeOnly?: boolean;
  readonly doc?: Document;
  readonly ownerAlias?: string;
  readonly signal?: AbortSignal;
}

/**
 * Validates and persists a sign-up, onboarding, or invite-accept profile draft onto the
 * authenticated caller's canonical `human:<id>` actor node with CAS, `0 ms` optimistic
 * document propagation, rollback on error, and override cleanup on abort.
 */
export async function saveSignupProfile(
  api: ProfileSettingsApi,
  draft: UserProfileData,
  opts?: SaveSignupProfileOptions,
): Promise<UserProfileSnapshot | null> {
  const checked = validateProfileDraft(draft, { allowEmptyDisplayName: true });
  if (!checked.ok) {
    const first = Object.values(checked.errors).find(Boolean) ?? 'Check your profile fields and try again.';
    throw makeApiError(first, 400, 'E_VALIDATION');
  }
  const mergeOnly = opts?.mergeOnly === true;
  if (mergeOnly && !hasSavedProfile(checked.value)) return null;
  const sig = opts?.signal;
  if (sig?.aborted) return null;
  const base = opts?.base ?? await api.load(sig);
  if (sig?.aborted) return null;
  const next: UserProfileData = mergeOnly
    ? {
        displayName: checked.value.displayName || base.profile.displayName,
        handle: checked.value.handle || base.profile.handle,
        title: checked.value.title || base.profile.title,
        bio: checked.value.bio || base.profile.bio,
        avatar: checked.value.avatar || base.profile.avatar,
      }
    : checked.value;
  if (sameProfileData(base.profile, next)) return base;

  const doc = opts?.doc;
  const alias = base.principal === 'human:owner' ? opts?.ownerAlias : undefined;
  if (doc) {
    setDocumentAuthorProfileOverride(doc, base.principal, toAuthorProfile(next), Number.POSITIVE_INFINITY, alias);
  }
  try {
    const saved = await api.save({
      principal: base.principal,
      expectedVersion: base.version,
      tags: base.tags,
      previous: base.profile,
      profile: next,
      allowEmptyDisplayName: true,
    }, sig);
    if (sig?.aborted) {
      if (doc) setDocumentAuthorProfileOverride(doc, base.principal, undefined);
      return null;
    }
    if (doc) applySavedProfileToDocument(doc, saved, alias);
    return saved;
  } catch (err) {
    if (doc) {
      if (sig?.aborted) {
        setDocumentAuthorProfileOverride(doc, base.principal, undefined);
      } else {
        const status = readErrorStatus(err);
        setDocumentAuthorProfileOverride(
          doc,
          base.principal,
          status !== 409 && base.version > 0 ? toAuthorProfile(base.profile, base.version) : undefined,
          status !== 409 && base.version > 0 ? base.version : 0,
          alias,
        );
      }
    }
    throw err;
  }
}

/** Configuration for mounting the compact sign-up/onboarding/invite-accept profile fields block. */
export interface MountCompactProfileFieldsOptions {
  readonly idPrefix?: string;
  readonly heading?: string;
  readonly displayNameHint?: string;
  readonly fallbackName?: string;
  readonly initial?: UserProfileData;
  readonly uploadAvatar?: (file: File, signal?: AbortSignal) => Promise<string>;
  readonly isOffline?: () => boolean;
  readonly onChange?: (draft: UserProfileData) => void;
  readonly onLayout?: () => void;
  readonly signal: AbortSignal;
}

/** Handle controlling a mounted compact profile fields block returned by {@link mountCompactProfileFields}. */
export interface MountedCompactProfileFields {
  readonly element: HTMLElement;
  getDraft(): UserProfileData;
  isDirty(): boolean;
  isUploading(): boolean;
  hasValue(): boolean;
  validate(opts?: { readonly focusInvalid?: boolean }): ProfileValidationResult;
  setInitial(profile: UserProfileData, fallbackName?: string): boolean;
  setDisabled(disabled: boolean, reason?: string): void;
  setUploadAvatar(fn: ((file: File, signal?: AbortSignal) => Promise<string>) | undefined): void;
  setExpanded(open: boolean): void;
  reset(next?: UserProfileData): void;
  dispose(): void;
}

let compactProfileSeq = 0;

/**
 * Mounts a compact, low-friction Display Name + collapsible optional profile details block
 * (with live `<imp-avatar>` preview and zero primary CTAs) for sign-up, first-run onboarding,
 * and invite-accept flows, reusing the exact {@link validateProfileDraft} and
 * {@link validateAvatarFile} rules from Settings -> Profile.
 */
export function mountCompactProfileFields(
  host: HTMLElement,
  opts: MountCompactProfileFieldsOptions,
): MountedCompactProfileFields {
  const doc = host.ownerDocument;
  defineAvatar();
  defineButton();
  defineField();
  defineInput();
  defineTextarea();
  ensureProfileStyles(doc);

  const ac = new AbortController();
  const onParentAbort = (): void => ac.abort();
  if (opts.signal.aborted) ac.abort();
  else opts.signal.addEventListener('abort', onParentAbort, { once: true });
  const sig = ac.signal;

  const detailsId = `${opts.idPrefix?.trim() || 'imp-wb-signup-prof'}-${++compactProfileSeq}-details`;
  let initial: UserProfileData = opts.initial ? { ...opts.initial } : { ...EMPTY_USER_PROFILE };
  let draft: UserProfileData = { ...initial };
  let fallback = (opts.fallbackName ?? '').trim();
  let errors: ProfileFieldErrors = {};
  let photoMsg = '';
  let photoTone: 'muted' | 'danger' = 'muted';
  let touched = false;
  let expanded = false;
  let disabled = false;
  let disabledReason = '';
  let uploading = false;
  let uploadGen = 0;
  let uploadFn = opts.uploadAvatar;

  const root = doc.createElement('div');
  root.className = 'imp-wb-profile imp-wb-profile-compact';
  root.dataset['part'] = 'signup-profile-fields';

  if (opts.heading) {
    const titleEl = doc.createElement('span');
    titleEl.className = 'imp-wb-profile-compact-title';
    titleEl.textContent = opts.heading;
    root.appendChild(titleEl);
  }

  const primaryRow = doc.createElement('div');
  primaryRow.className = 'imp-wb-profile-compact-row';
  const avatarEl = doc.createElement('imp-avatar') as ImpAvatar;
  avatarEl.size = 'md';
  avatarEl.dataset['part'] = 'signup-profile-avatar';

  const revalidateField = (key: ProfileFieldKey): void => {
    const res = validateProfileDraft(draft, { allowEmptyDisplayName: true });
    if (res.ok || !res.errors[key]) delete errors[key];
    else errors[key] = res.errors[key];
  };

  const mkInput = (
    key: 'displayName' | 'handle' | 'title',
    cfg: {
      readonly label: string;
      readonly name: string;
      readonly placeholder: string;
      readonly autocomplete: string;
      readonly hint?: string;
      readonly spellcheck?: boolean;
    },
  ): { readonly field: ImpField; readonly input: ImpInput } => {
    const field = doc.createElement('imp-field') as ImpField;
    field.label = cfg.label;
    if (cfg.hint) field.hint = cfg.hint;
    field.dataset['field'] = `signup-${cfg.name}`;
    const input = doc.createElement('imp-input') as ImpInput;
    input.size = 'sm';
    input.type = 'text';
    input.name = cfg.name;
    input.placeholder = cfg.placeholder;
    input.setAttribute('aria-label', cfg.label);
    input.setAttribute('autocomplete', cfg.autocomplete);
    if (cfg.spellcheck === false) input.setAttribute('spellcheck', 'false');
    input.dataset['signupProfileInput'] = cfg.name;
    const onInput = (): void => {
      const nextVal = input.value;
      if (draft[key] === nextVal) return;
      touched = true;
      draft = { ...draft, [key]: nextVal };
      if (errors[key]) revalidateField(key);
      render();
      opts.onChange?.(draft);
    };
    input.addEventListener('input', onInput, { signal: sig });
    input.addEventListener('imp-input', onInput, { signal: sig });
    input.addEventListener('focusout', () => {
      revalidateField(key);
      render();
    }, { signal: sig });
    field.appendChild(input);
    return { field, input };
  };

  const nameCtl = mkInput('displayName', {
    label: 'Display name',
    name: 'display_name',
    placeholder: 'e.g. Alex Rivera',
    autocomplete: 'name',
    ...(opts.displayNameHint ? { hint: opts.displayNameHint } : {}),
  });
  primaryRow.append(avatarEl, nameCtl.field);

  const toggleBtn = makeBtn(doc, 'Add profile details', 'ghost', 'toggle-profile-details', () => {
    expanded = !expanded;
    render();
  }, sig);
  toggleBtn.className = 'imp-wb-profile-compact-toggle';
  toggleBtn.setAttribute('aria-expanded', 'false');
  toggleBtn.setAttribute('aria-controls', detailsId);

  const details = doc.createElement('div');
  details.id = detailsId;
  details.className = 'imp-wb-profile-form imp-wb-profile-compact-details';
  details.dataset['part'] = 'signup-profile-details';
  details.hidden = true;

  const handleCtl = mkInput('handle', {
    label: 'Username',
    name: 'handle',
    placeholder: 'e.g. alex.r',
    autocomplete: 'username',
    hint: 'Optional @handle',
    spellcheck: false,
  });
  const titleCtl = mkInput('title', {
    label: 'Role or title',
    name: 'title',
    placeholder: 'e.g. Engineer',
    autocomplete: 'organization-title',
    hint: 'Optional',
  });
  const grid = doc.createElement('div');
  grid.className = 'imp-wb-profile-grid';
  grid.append(handleCtl.field, titleCtl.field);

  const bioField = doc.createElement('imp-field') as ImpField;
  bioField.label = 'Bio';
  bioField.hint = `Optional, up to ${MAX_PROFILE_BIO_CHARS} characters.`;
  bioField.dataset['field'] = 'signup-bio';
  const bioInput = doc.createElement('imp-textarea') as ImpTextarea;
  bioInput.name = 'bio';
  bioInput.rows = 2;
  bioInput.placeholder = 'A short note about you';
  bioInput.setAttribute('aria-label', 'Bio');
  bioInput.dataset['signupProfileInput'] = 'bio';
  const onBioInput = (): void => {
    const nextVal = bioInput.value;
    if (draft.bio === nextVal) return;
    touched = true;
    draft = { ...draft, bio: nextVal };
    if (errors.bio) revalidateField('bio');
    render();
    opts.onChange?.(draft);
  };
  bioInput.addEventListener('input', onBioInput, { signal: sig });
  bioInput.addEventListener('imp-input', onBioInput, { signal: sig });
  bioInput.addEventListener('focusout', () => {
    revalidateField('bio');
    render();
  }, { signal: sig });
  bioField.appendChild(bioInput);

  const photoRow = doc.createElement('div');
  photoRow.className = 'imp-wb-profile-photo-actions';
  photoRow.dataset['part'] = 'signup-profile-photo';
  const fileInput = doc.createElement('input');
  fileInput.type = 'file';
  fileInput.accept = 'image/png,image/jpeg,image/webp,image/gif';
  fileInput.hidden = true;
  fileInput.tabIndex = -1;
  fileInput.dataset['part'] = 'signup-profile-avatar-input';
  fileInput.setAttribute('aria-label', 'Choose profile photo');
  const uploadBtn = makeBtn(doc, 'Upload photo', 'outline', 'signup-upload-avatar', () => {
    fileInput.value = '';
    fileInput.click();
  }, sig);
  const removePhotoBtn = makeBtn(doc, 'Remove photo', 'ghost', 'signup-remove-avatar', () => {
    touched = true;
    draft = { ...draft, avatar: '' };
    delete errors.avatar;
    photoMsg = '';
    photoTone = 'muted';
    render();
    opts.onChange?.(draft);
  }, sig);
  const photoNote = doc.createElement('p');
  photoNote.className = 'imp-wb-profile-compact-note';
  photoNote.dataset['part'] = 'signup-profile-photo-msg';
  photoNote.setAttribute('role', 'status');
  photoNote.setAttribute('aria-live', 'polite');
  photoRow.append(uploadBtn, removePhotoBtn, fileInput, photoNote);

  fileInput.addEventListener('change', () => {
    const file = fileInput.files?.[0];
    fileInput.value = '';
    if (!file || !uploadFn || sig.aborted || uploading || disabled) return;
    const check = validateAvatarFile(file);
    if (!check.ok) {
      photoMsg = check.error;
      photoTone = 'danger';
      render();
      return;
    }
    if (opts.isOffline?.()) {
      photoMsg = 'Reconnect to upload a profile photo.';
      photoTone = 'danger';
      render();
      return;
    }
    const gen = ++uploadGen;
    uploading = true;
    photoMsg = 'Uploading photo\u2026';
    photoTone = 'muted';
    render();
    void uploadFn(file, sig)
      .then((path) => {
        if (sig.aborted || gen !== uploadGen) return;
        const clean = path.trim();
        if (!isSafeProfileAvatarPath(clean)) {
          photoMsg = 'Upload returned an unsafe photo path.';
          photoTone = 'danger';
          return;
        }
        touched = true;
        draft = { ...draft, avatar: clean };
        delete errors.avatar;
        photoMsg = 'Photo ready.';
        photoTone = 'muted';
        opts.onChange?.(draft);
      })
      .catch((err: unknown) => {
        if (sig.aborted || gen !== uploadGen) return;
        photoMsg = readErrorMessage(err, 'Could not upload profile photo.');
        photoTone = 'danger';
      })
      .finally(() => {
        if (gen === uploadGen) {
          uploading = false;
          render();
        }
      });
  }, { signal: sig });

  details.append(grid, bioField, photoRow);

  const noteEl = doc.createElement('p');
  noteEl.className = 'imp-wb-profile-compact-note';
  noteEl.dataset['part'] = 'signup-profile-note';
  noteEl.hidden = true;

  root.append(primaryRow, toggleBtn, details, noteEl);

  const syncInputs = (): void => {
    if (nameCtl.input.value !== draft.displayName) nameCtl.input.value = draft.displayName;
    if (handleCtl.input.value !== draft.handle) handleCtl.input.value = draft.handle;
    if (titleCtl.input.value !== draft.title) titleCtl.input.value = draft.title;
    if (bioInput.value !== draft.bio) bioInput.value = draft.bio;
  };

  const render = (): void => {
    if (sig.aborted) return;
    const locked = disabled || uploading;
    const shown = draft.displayName.trim() || barePrincipal(fallback) || 'You';
    if (avatarEl.name !== shown) avatarEl.name = shown;
    const safeAv = draft.avatar && isSafeProfileAvatarPath(draft.avatar) ? draft.avatar : '';
    if (avatarEl.src !== safeAv) avatarEl.src = safeAv;

    const applyField = (field: ImpField, ctl: ImpInput | ImpTextarea, err: string | undefined): void => {
      const msg = err ?? '';
      if (field.error !== msg) field.error = msg;
      if (ctl.invalid !== Boolean(msg)) ctl.invalid = Boolean(msg);
      if (ctl.disabled !== locked) ctl.disabled = locked;
    };
    applyField(nameCtl.field, nameCtl.input, errors.displayName);
    applyField(handleCtl.field, handleCtl.input, errors.handle);
    applyField(titleCtl.field, titleCtl.input, errors.title);
    applyField(bioField, bioInput, errors.bio);

    const hasExtra = Boolean(draft.handle.trim() || draft.title.trim() || draft.bio.trim() || draft.avatar);
    const toggleLabel = expanded
      ? 'Hide profile details'
      : hasExtra ? 'Edit profile details' : 'Add profile details';
    if (toggleBtn.textContent !== toggleLabel) toggleBtn.textContent = toggleLabel;
    toggleBtn.setAttribute('aria-expanded', expanded ? 'true' : 'false');
    toggleBtn.disabled = disabled;
    details.hidden = !expanded;

    photoRow.hidden = !uploadFn;
    uploadBtn.disabled = locked || opts.isOffline?.() === true;
    uploadBtn.loading = uploading;
    removePhotoBtn.hidden = !draft.avatar;
    removePhotoBtn.disabled = locked;
    const avErr = errors.avatar ?? '';
    const msg = avErr || photoMsg || 'PNG, JPEG, WebP, or GIF, up to 2 MiB.';
    const tone = avErr ? 'danger' : photoTone;
    if (photoNote.textContent !== msg) photoNote.textContent = msg;
    photoNote.dataset['tone'] = tone;

    noteEl.hidden = !disabledReason;
    if (noteEl.textContent !== disabledReason) noteEl.textContent = disabledReason;
    opts.onLayout?.();
  };

  syncInputs();
  render();
  host.replaceChildren(root);

  const focusFirstInvalid = (errs: ProfileFieldErrors): void => {
    const target: HTMLElement | null = errs.displayName
      ? nameCtl.input
      : errs.handle
        ? handleCtl.input
        : errs.title
          ? titleCtl.input
          : errs.bio
            ? bioInput
            : errs.avatar && uploadFn
              ? uploadBtn
              : null;
    if (!target) return;
    const inner = target.querySelector<HTMLElement>('input, textarea') ?? target;
    try { inner.focus({ preventScroll: false }); } catch { /* ignore */ }
  };

  return {
    element: root,
    getDraft: () => ({ ...draft }),
    isDirty: () => !sameProfileData(draft, initial),
    isUploading: () => uploading,
    hasValue: () => Boolean(
      draft.displayName.trim()
      || draft.handle.trim().replace(/^@/, '')
      || draft.title.trim()
      || draft.bio.trim()
      || draft.avatar.trim(),
    ),
    validate(vOpts) {
      const res = validateProfileDraft(draft, { allowEmptyDisplayName: true });
      if (res.ok) {
        errors = {};
        render();
        return res;
      }
      errors = { ...res.errors };
      if (errors.handle || errors.title || errors.bio || errors.avatar) expanded = true;
      render();
      if (vOpts?.focusInvalid) focusFirstInvalid(errors);
      return res;
    },
    setInitial(profile, nextFallback) {
      if (nextFallback !== undefined) fallback = nextFallback.trim();
      initial = { ...profile };
      const applied = !touched;
      if (applied) {
        draft = { ...profile };
        errors = {};
        syncInputs();
      }
      render();
      return applied;
    },
    setDisabled(nextDisabled, reason = '') {
      disabled = nextDisabled;
      disabledReason = nextDisabled ? reason : '';
      render();
    },
    setUploadAvatar(fn) {
      uploadFn = fn;
      render();
    },
    setExpanded(open) {
      expanded = open;
      render();
    },
    reset(next) {
      uploadGen += 1;
      uploading = false;
      touched = false;
      expanded = false;
      errors = {};
      photoMsg = '';
      photoTone = 'muted';
      initial = next ? { ...next } : { ...EMPTY_USER_PROFILE };
      draft = { ...initial };
      syncInputs();
      render();
    },
    dispose() {
      uploadGen += 1;
      opts.signal.removeEventListener('abort', onParentAbort);
      ac.abort();
      host.replaceChildren();
    },
  };
}
