/**
 * `@imp/doors` — Two-Way vs One-Way action discipline, parent-owned `ConfirmGate`,
 * and capability + taint enforcement.
 */
export {
  OneWay,
  TwoWay,
  can,
  clampTaintedManifest,
  confirmOneWay,
  isReadOnlyCapability,
  propose,
  type ActionDescriptor,
  type Capability,
  type CapabilityManifest,
  type DoorActionResult,
  type DoorClass,
  type OneWayActionDescriptor,
  type OneWayConfirmRequest,
  type TwoWayActionDescriptor,
} from '../core/doors';
