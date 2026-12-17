/**
 * `@imp` Thread Forking & Branch Lineage Feature Slice (`ui/widgets/branches/`) —
 * pure ES2022 module owning the collapsible branch lineage drawer and dockable
 * `thread-branches` widget backed by `CL-12A` (`fork_conversation` & `branch_lineage`).
 */

import {createBranchesController} from './branch_drawer';
import type {BranchesHostAdapter, BranchesPaneApi} from './types';

export {createBranchesController} from './branch_drawer';
export {ensureBranchPaneStyles} from './styles';
export type {
  BranchesHostAdapter,
  BranchesPaneApi,
  BranchHop,
  BranchLineageData,
  BranchNodeSummary,
  BranchSummary,
  LineageMessage,
  ThreadForkResponse,
  ThreadLineageResponse,
} from './types';

/** Registers the dockable `thread-branches` widget and returns the `BranchesPaneApi` controller. */
export function registerBranchesFeature(
  host: BranchesHostAdapter,
): BranchesPaneApi {
  const {api, mountInto} = createBranchesController(host);

  host.registerWidget({
    kind: 'thread-branches',
    title: 'Thread Branches',
    splitMenu: true,
    preserveDom: true,
    render: (body) => {
      if (body.dataset.branchesMounted === '1') {
        void api.refresh();
        return;
      }
      body.dataset.branchesMounted = '1';
      mountInto(body, 'inline');
      void api.refresh();
    },
  });

  return api;
}
