import {openConfirmGate} from '../components/confirm_gate';

/** Two-way (optimistic + undoable) vs One-way (explicitly gated) action classification. */
export type DoorClass = 'two-way' | 'one-way';

/** Capability identifier requested or granted to a surface. */
export type Capability =
  | 'store.read'
  | 'store.write'
  | 'agent.spawn'
  | 'shell'
  | (string & {});

/** Declarative capability manifest for generated widgets and 1P features. */
export interface CapabilityManifest {
  reads?: readonly string[];
  capabilities: readonly Capability[];
  tainted?: boolean;
}

/** Confirmation descriptor for a One-Way door action. */
export interface OneWayConfirmRequest {
  id?: string;
  title: string;
  summary: string;
  bannerTitle?: string;
  target?: string;
  actionLabel?: string;
  cancelLabel?: string;
  confirmAction?: string;
  cancelAction?: string;
  popupAttrs?: Record<string, string>;
  tone?: 'warn' | 'bad';
  capabilities?: readonly Capability[];
  details?: DetailKVPair[];
}

export interface TwoWayActionDescriptor<TArgs = void, TResult = unknown> {
  id: string;
  label: string;
  door: 'two-way';
  capabilities?: readonly Capability[];
  run: (args: TArgs) => Promise<TResult> | TResult;
  undo?: (result: TResult, args: TArgs) => Promise<void> | void;
}

export interface OneWayActionDescriptor<TArgs = void, TResult = unknown> {
  id: string;
  label: string;
  door: 'one-way';
  capabilities?: readonly Capability[];
  confirm: OneWayConfirmRequest | ((args: TArgs) => OneWayConfirmRequest);
  run: (args: TArgs) => Promise<TResult> | TResult;
}

export type ActionDescriptor<TArgs = void, TResult = unknown> =
  | TwoWayActionDescriptor<TArgs, TResult>
  | OneWayActionDescriptor<TArgs, TResult>;

export type DoorActionResult<TResult = unknown> =
  | {
      ok: true;
      door: DoorClass;
      value: TResult;
      undo?: () => Promise<void>;
    }
  | {
      ok: false;
      door: 'one-way';
      cancelled: true;
    };

interface WidgetBridgeConfirmHost {
  IMP_WIDGET?: {
    confirmOneWay?: (req: OneWayConfirmRequest) => Promise<boolean>;
    action?: (name: string, payload?: unknown) => Promise<unknown>;
  };
}

/** Construct a typed Two-Way (optimistic + undoable) action descriptor. */
export function TwoWay<TArgs = void, TResult = unknown>(
  spec: Omit<TwoWayActionDescriptor<TArgs, TResult>, 'door'>,
): TwoWayActionDescriptor<TArgs, TResult> {
  return {...spec, door: 'two-way'};
}

/** Construct a typed One-Way (explicitly confirmation-gated) action descriptor. */
export function OneWay<TArgs = void, TResult = unknown>(
  spec: Omit<OneWayActionDescriptor<TArgs, TResult>, 'door'>,
): OneWayActionDescriptor<TArgs, TResult> {
  return {...spec, door: 'one-way'};
}

/** Check whether a capability is read-only (`store.read` or `store.read:*`). */
export function isReadOnlyCapability(cap: Capability): boolean {
  return cap === 'store.read' || cap.startsWith('store.read:');
}

/** Clamp a tainted turn's capability manifest strictly to read-only capabilities. */
export function clampTaintedManifest(
  manifest: CapabilityManifest,
): CapabilityManifest {
  if (!manifest.tainted) return manifest;
  return {
    ...manifest,
    capabilities: manifest.capabilities.filter((cap) =>
      isReadOnlyCapability(cap),
    ),
  };
}

/** Evaluate whether `capability` is allowed by `manifest` (clamping tainted manifests to `store.read*`). */
export function can(
  capability: Capability,
  manifest?: CapabilityManifest | null,
): boolean {
  if (!manifest) return false;
  const effective = clampTaintedManifest(manifest);
  if (effective.capabilities.includes(capability)) return true;
  const colonIdx = capability.indexOf(':');
  return colonIdx > 0 && effective.capabilities.includes(capability.slice(0, colonIdx));
}

function extractConfirmResult(resp: unknown): boolean {
  if (typeof resp === 'boolean') return resp;
  if (!resp || typeof resp !== 'object') return false;
  if ('ok' in resp) {
    const env = resp as {ok?: unknown; data?: unknown};
    if (env.ok === false) return false;
    if ('data' in env) return extractConfirmResult(env.data);
  }
  return 'confirmed' in resp ? Boolean((resp as {confirmed?: unknown}).confirmed) : false;
}

/** Request parent-owned confirmation for a One-Way door action (`IMP_WIDGET` in sandbox, `<imp-confirm-gate>` in 1P). */
export async function confirmOneWay(
  req: OneWayConfirmRequest,
): Promise<boolean> {
  const bridge =
    typeof window !== 'undefined'
      ? (window as unknown as WidgetBridgeConfirmHost).IMP_WIDGET
      : undefined;

  if (bridge) {
    if (typeof bridge.confirmOneWay === 'function') {
      return extractConfirmResult(await bridge.confirmOneWay(req));
    }
    if (typeof bridge.action === 'function') {
      return extractConfirmResult(await bridge.action('confirm_one_way', req));
    }
    return false;
  }

  return openConfirmGate(req);
}

/** Execute an action descriptor according to its `DoorClass` (`two-way` optimistic + undo vs `one-way` gated). */
export async function propose<TArgs = void, TResult = unknown>(
  desc: ActionDescriptor<TArgs, TResult>,
  args: TArgs,
  manifest?: CapabilityManifest | null,
): Promise<DoorActionResult<TResult>> {
  if (manifest && desc.capabilities && desc.capabilities.length) {
    for (const cap of desc.capabilities) {
      if (!can(cap, manifest)) {
        throw new Error(`Capability denied for action "${desc.id}": ${cap}`);
      }
    }
  }

  if (desc.door === 'one-way') {
    const req =
      typeof desc.confirm === 'function' ? desc.confirm(args) : desc.confirm;
    const confirmed = await confirmOneWay({
      ...req,
      capabilities: req.capabilities ?? desc.capabilities,
    });
    if (!confirmed) {
      return {ok: false, door: 'one-way', cancelled: true};
    }
    const value = await desc.run(args);
    return {ok: true, door: 'one-way', value};
  }

  const value = await desc.run(args);
  const undoFn = desc.undo
    ? async (): Promise<void> => {
        await desc.undo?.(value, args);
      }
    : undefined;
  return {ok: true, door: 'two-way', value, undo: undoFn};
}
