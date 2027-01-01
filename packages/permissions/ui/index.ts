// packages/permissions/ui/index.ts — First-party `[slots.ui]` entry for
// `permissions@1`: registers the inline Decision Card (What, Where, When)
// scope picker and Settings Permissions rule-manager panel on the host Document.
// Zero cross-plugin imports; zero primary-nav (`bottom-nav`) chrome slots.

import {
  type PermissionsUiProvider,
  registerPermissionsUiProvider,
} from '@imp/components/decision_commit.js';
import { createPermissionScopePicker, syncPermissionCardActions } from './decision_card.js';
import {
  PERMISSION_RULES_NODE_ID,
  buildPermissionRule,
  createPermissionRulesApi,
  preparePermissionRuleCommit,
} from './policy.js';
import { mountPermissionsSettingsPanel } from './settings_panel.js';

export * from './policy.js';
export * from './decision_card.js';
export * from './settings_panel.js';

export const PERMISSIONS_PLUGIN_NAME = 'permissions' as const;
export const PERMISSIONS_SCOPE_BLOCK_KIND = 'permissions.scope' as const;
export const PERMISSIONS_SETTINGS_BLOCK_KIND = 'permissions.settings' as const;

export interface PermissionsWorkbenchHost {
  readonly document: Document;
  registerPlugin(contribution: {
    readonly plugin: 'permissions';
    readonly chrome?: readonly [];
  }): () => void;
}

/** Builds the frozen {@link PermissionsUiProvider} backed by `packages/permissions/ui`. */
export function createPermissionsUiProvider(): PermissionsUiProvider {
  return Object.freeze({
    rulesNodeId: PERMISSION_RULES_NODE_ID,
    createScopePicker: createPermissionScopePicker,
    syncCardActions: syncPermissionCardActions,
    buildRule: buildPermissionRule,
    prepareRuleCommit: preparePermissionRuleCommit,
    createRulesApi: createPermissionRulesApi,
    mountSettingsPanel: mountPermissionsSettingsPanel,
  });
}

/** Registers the `permissions` UI provider on `doc` until disposed or `signal` aborts. */
export function registerPermissionsUi(doc: Document, signal?: AbortSignal): () => void {
  return registerPermissionsUiProvider(doc, createPermissionsUiProvider(), signal);
}

/** Registers `packages/permissions/ui` with Workbench (zero primary-nav slots). */
export function registerWorkbenchPlugin(wb: PermissionsWorkbenchHost): () => void {
  const unregisterProvider = registerPermissionsUi(wb.document);
  const unregisterPlugin = wb.registerPlugin({ plugin: PERMISSIONS_PLUGIN_NAME, chrome: [] });
  return () => {
    unregisterProvider();
    unregisterPlugin();
  };
}
