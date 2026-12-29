import type { ImpClient } from '@imp/core/host/client';
import type { DictationEnv, SpeechServiceDescriptor, TranscribeStatusResponse } from './dictation.js';

export const NO_SVC: TranscribeStatusResponse = { enabled: false, provider: 'none' };
const JSON_HDR = { 'content-type': 'application/json', accept: 'application/json' };
const STORE_READ_PATH = ['', 'api', 'v1', 'read'].join('/');
const AUTH_EXCHANGE_PATHS = [
  ['', 'api', 'auth', 'exchange'].join('/'),
  ['', 'api', 'v1', 'auth', 'exchange'].join('/'),
] as const;

export type SpeechTarget =
  | { readonly kind: 'service'; readonly v1Base: string; readonly desc: SpeechServiceDescriptor | null }
  | { readonly kind: 'legacy' };

export interface TokenCacheEntry {
  readonly token: string;
  readonly expMs: number;
}

export function serviceV1Base(raw: string): string | null {
  const t = raw.trim().replace(/\/+$/, '');
  if (!t) return null;
  try {
    const u = new URL(t, globalThis.location?.origin || 'http://127.0.0.1');
    if (u.username || u.password) return null;
    if (u.protocol !== 'https:' && !(u.protocol === 'http:' && /^(localhost|127\.0\.0\.1|\[::1\]|::1)$/i.test(u.hostname))) {
      return null;
    }
    const p = u.pathname.replace(/\/+$/, '');
    return `${u.origin}${p.endsWith('/v1') ? p : `${p}/v1`}`;
  } catch {
    return null;
  }
}

export async function resolveServiceToken(
  env: DictationEnv,
  desc: SpeechServiceDescriptor | null,
  doFetch: ((path: string, init?: RequestInit) => Promise<Response>) | undefined,
  tokenCache: { current: TokenCacheEntry | null },
): Promise<string | null> {
  if (env.getServiceToken) return (await env.getServiceToken(desc).catch(() => null))?.trim() || null;
  if (env.serviceToken?.trim()) return env.serviceToken.trim();
  if (tokenCache.current && Date.now() < tokenCache.current.expMs - 10_000) {
    return tokenCache.current.token;
  }
  if (desc?.auth_mode === 'store_token_exchange' && doFetch) {
    const init: RequestInit = {
      method: 'POST',
      headers: JSON_HDR,
      body: JSON.stringify({
        service_id: desc.slug ? `service:${desc.slug}` : 'service:speech2text',
        scopes: desc.required_scopes ?? ['speech:transcribe'],
      }),
    };
    let r = await doFetch(AUTH_EXCHANGE_PATHS[0], init).catch(() => null);
    if (r?.status === 404) r = await doFetch(AUTH_EXCHANGE_PATHS[1], init).catch(() => null);
    if (r?.ok) {
      const j = (await r.json().catch(() => null)) as {
        readonly token?: unknown;
        readonly expires_at_ms?: unknown;
        readonly expires_in_secs?: unknown;
      } | null;
      if (j && typeof j.token === 'string' && j.token.trim()) {
        tokenCache.current = {
          token: j.token.trim(),
          expMs: typeof j.expires_at_ms === 'number'
            ? j.expires_at_ms
            : Date.now() + (typeof j.expires_in_secs === 'number' ? j.expires_in_secs : 60) * 1000,
        };
        return tokenCache.current.token;
      }
    }
  }
  return null;
}

export async function serviceFetch(
  env: DictationEnv,
  doFetch: ((path: string, init?: RequestInit) => Promise<Response>) | undefined,
  v1Base: string,
  path: string,
  desc: SpeechServiceDescriptor | null,
  tokenCache: { current: TokenCacheEntry | null },
  init: RequestInit,
): Promise<Response> {
  const transport = env.fetch ?? doFetch;
  if (!transport) throw new Error('fetch unavailable');
  const tok = await resolveServiceToken(env, desc, doFetch, tokenCache);
  const h = new Headers(init.headers);
  if (tok) h.set('authorization', `Bearer ${tok}`);
  return transport(`${v1Base}${path}`, { ...init, headers: h, credentials: 'omit' });
}

export async function discoverServiceFromStore(
  doFetch: ((path: string, init?: RequestInit) => Promise<Response>) | undefined,
): Promise<SpeechTarget | null> {
  if (!doFetch) return null;
  try {
    const r = await doFetch(STORE_READ_PATH, {
      method: 'POST',
      headers: JSON_HDR,
      body: '{"op":"read","read":{"Node":{"id":"service:speech2text"}}}',
    });
    if (!r.ok) return null;
    const d = ((await r.json()) as {
      readonly result?: { readonly Node?: { readonly body?: SpeechServiceDescriptor } | null };
    }).result?.Node?.body;
    if (!d || typeof d.endpoint_url !== 'string' || d.exposure === 'agent_only') return null;
    const v1Base = serviceV1Base(d.endpoint_url);
    return v1Base ? { kind: 'service', v1Base, desc: d } : null;
  } catch {
    return null;
  }
}

export async function resolveAndFetchStatus(opts: {
  readonly env: DictationEnv;
  readonly client: ImpClient | undefined;
  readonly provider: string;
  readonly endpoint: string | undefined;
  readonly doFetch: ((path: string, init?: RequestInit) => Promise<Response>) | undefined;
  readonly targetCache: { current: SpeechTarget | null };
  readonly tokenCache: { current: TokenCacheEntry | null };
}): Promise<TranscribeStatusResponse> {
  const { env, client, provider, endpoint, doFetch, targetCache, tokenCache } = opts;
  try {
    if (!targetCache.current) {
      const directUrl =
        env.serviceDescriptor !== undefined
          ? env.serviceDescriptor && env.serviceDescriptor.exposure !== 'agent_only'
            ? env.serviceDescriptor.endpoint_url
            : ''
          : env.serviceUrl;
      if (directUrl !== undefined) {
        const v1Base = serviceV1Base(directUrl);
        if (!v1Base) return NO_SVC;
        targetCache.current = { kind: 'service', v1Base, desc: env.serviceDescriptor ?? null };
      } else if (
        env.discoverService === true ||
        Boolean(client && (client.baseUrl || client.authKind === 'bearer'))
      ) {
        const svc = await discoverServiceFromStore(doFetch);
        if (svc) targetCache.current = svc;
        else if (provider === 'server' && endpoint) {
          const v1Base = serviceV1Base(endpoint);
          if (!v1Base) return NO_SVC;
          targetCache.current = { kind: 'service', v1Base, desc: null };
        } else if (env.legacyFallback === true && doFetch) {
          targetCache.current = { kind: 'legacy' };
        } else {
          return NO_SVC;
        }
      } else if (provider === 'server' && endpoint) {
        const v1Base = serviceV1Base(endpoint);
        if (!v1Base) return NO_SVC;
        targetCache.current = { kind: 'service', v1Base, desc: null };
      }
    }

    const tgt = targetCache.current;
    const resp =
      tgt?.kind === 'service'
        ? await serviceFetch(env, doFetch, tgt.v1Base, '/transcribe/status', tgt.desc, tokenCache, {
            headers: { accept: 'application/json' },
          })
        : env.legacyFallback !== false && doFetch
          ? await doFetch('/api/transcribe/status', { headers: { accept: 'application/json' } })
          : null;
    if (!resp) return NO_SVC;
    if (
      tgt?.kind !== 'service' &&
      (resp.status === 404 || resp.status === 405 || resp.status === 501) &&
      env.discoverService !== false
    ) {
      const svc = await discoverServiceFromStore(doFetch);
      if (svc) {
        targetCache.current = svc;
        return await resolveAndFetchStatus(opts);
      }
    }
    if (!resp.ok) {
      if (resp.status === 401) tokenCache.current = null;
      return NO_SVC;
    }
    if (!targetCache.current) targetCache.current = { kind: 'legacy' };
    const body = (await resp.json()) as Partial<TranscribeStatusResponse>;
    return {
      enabled: Boolean(body.enabled),
      provider: typeof body.provider === 'string' ? body.provider : 'none',
      model: typeof body.model === 'string' ? body.model : null,
      ...(typeof body.max_bytes === 'number' ? { max_bytes: body.max_bytes } : {}),
      ...(typeof body.max_duration_secs === 'number'
        ? { max_duration_secs: body.max_duration_secs }
        : {}),
    };
  } catch {
    return NO_SVC;
  }
}
