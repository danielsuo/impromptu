// Lazy-loaded Welcome/Demo entry, 4-step Cloud Setup <imp-drawer>, and Settings -> Cloud & Migration (specs/cloud.md, INV-CLOUD-13).
import { type BadgeTone, type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ButtonVariant, type ImpButton, defineButton } from '@imp/components/button';
import { type CalloutTone, type ImpCallout, defineCallout } from '@imp/components/callout';
import { type ImpCheckbox, defineCheckbox } from '@imp/components/checkbox';
import { type ImpConfirmGate, defineConfirmGate } from '@imp/components/confirm_gate';
import { ImpDrawer } from '@imp/components/drawer';
import { type ImpInput, defineInput } from '@imp/components/input';
import { type ImpMeter, defineMeter } from '@imp/components/meter';
import { type ImpProgress, defineProgress } from '@imp/components/progress';
import { type ImpSelect, defineSelect } from '@imp/components/select';
import { type ImpSwitch, defineSwitch } from '@imp/components/switch';
import { createWorkingToasts } from '@imp/components/toast';
import { sha256HexCanonicalJson } from '@imp/core/commands';
import type { ConfirmIntent } from '@imp/core/doors';
import {
  MISSING_VALUE,
  formatBytes,
  formatCount,
  formatDate,
  formatDuration,
  formatNumber,
} from '@imp/core/format';
import { type ImpClient, getDefaultImpClient } from '@imp/core/host/client';
import type { ProviderSetupApi } from './provider_onboarding';

export type CloudProviderId = 'aws' | 'gcp' | 'azure';
export type CloudConnectModeId = 'tailscale' | 'pairing';
export type CloudLauncherStep = 1 | 2 | 3 | 4;

export interface CloudConnectModeSpec {
  readonly id: CloudConnectModeId;
  readonly label: string;
  readonly default: boolean;
  readonly open_inbound_ports: readonly number[];
  readonly auth_key_url?: string;
  readonly dns_admin_url?: string;
  readonly pairing_ttl_secs?: number;
  readonly max_failed_attempts?: number;
}

export interface CloudPostgresModeSpec {
  readonly id: string;
  readonly label: string;
  readonly default: boolean;
  readonly default_sku?: string;
  readonly allowed_skus?: readonly string[];
  readonly storage_gb?: number;
  readonly autogrow?: boolean;
}

export interface CloudComputeSpec {
  readonly default_sku: string;
  readonly allowed_skus: readonly string[];
  readonly ram_mib: number;
  readonly disk_type: string;
  readonly disk_tier?: string;
  readonly disk_size_gb: number;
  readonly disk_class: string;
}

export interface CloudBudgetThreshold {
  readonly percent: number;
  readonly type: string;
}

export interface CloudBudgetAlertSpec {
  readonly amount_usd: number;
  readonly thresholds: readonly CloudBudgetThreshold[];
}

export interface CloudParameterSpec {
  readonly type: string;
  readonly default?: string | number | boolean;
  readonly default_expr?: string;
  readonly required?: boolean;
  readonly allowed?: readonly string[];
  readonly min?: number;
  readonly max?: number;
  readonly secret: boolean;
  readonly url_param: string | null;
}

export interface CloudProviderSpec {
  readonly id: CloudProviderId;
  readonly name: string;
  readonly badge: string;
  readonly free_tier_expires_months: number;
  readonly egress_cap_mb: number;
  readonly egress_warning_mb?: number;
  readonly egress_conserve_mb?: number;
  readonly egress_conserve_default: boolean;
  readonly template_path: string;
  readonly template_url?: string;
  readonly source_template_path?: string;
  readonly ui_definition_path?: string;
  readonly launch_url_template?: string;
  readonly default_launch_url?: string;
  readonly script_path?: string;
  readonly script_url?: string;
  readonly script_command_template?: string;
  readonly script_command?: string;
  readonly default_region: string;
  readonly regions: readonly string[];
  readonly compute: CloudComputeSpec;
  readonly postgres_modes: readonly CloudPostgresModeSpec[];
  readonly budget_alert: CloudBudgetAlertSpec;
  readonly eligibility_summary: string;
  readonly teardown_hint: string;
  readonly parameters: Readonly<Record<string, CloudParameterSpec>>;
}

export interface CloudManifest {
  readonly schema_version: number;
  readonly release_tag: string;
  readonly eligibility_disclaimer: string;
  readonly connect_modes: readonly CloudConnectModeSpec[];
  readonly providers: Readonly<Record<CloudProviderId, CloudProviderSpec>>;
}

export interface CloudLaunchSelection {
  readonly region?: string;
  readonly postgresMode?: string;
  readonly instanceType?: string;
  readonly connectMode?: CloudConnectModeId;
  /** Optional non-secret template parameters; any secret or unmapped key is strictly dropped. */
  readonly extraParams?: Readonly<Record<string, string>>;
}

export interface CloudTargetProbeReport {
  readonly target_url: string;
  readonly ready: boolean;
  readonly readyz_status: number;
  readonly hello_status: number;
  readonly store_ok: boolean;
  readonly store_uid?: string;
  readonly instance_id?: string;
  readonly protocol_version?: number;
  readonly version?: string;
  readonly boot_id?: string;
}

export interface CloudTargetConnectRequest {
  readonly target_url: string;
  readonly pairing_token?: string;
  readonly bearer_token?: string;
  readonly expected_instance_id?: string;
  readonly expected_store_uid?: string;
  readonly label?: string;
}

export interface PinnedCloudTarget {
  readonly target_url: string;
  readonly instance_id: string;
  readonly store_uid?: string;
  readonly secret_key: string;
  readonly connected_at_utc: string;
}

export interface ParsedCloudTarget {
  readonly kind: 'https' | 'postgres';
  readonly targetUrl: string;
  /** Credential-free, query-secret-free display string safe to render in the DOM. */
  readonly displayUrl: string;
  /** Extracted Mode B `?pair=` token (in-memory only; never rendered or stored). */
  readonly pairingToken?: string;
}

export interface CloudProviderTileStatus {
  readonly id: string;
  readonly label: string;
  readonly verified: boolean;
  readonly detail?: string;
}

export interface CloudLauncherMigrationSnapshot {
  readonly phase: string;
  readonly snapshotProgressPct: number;
  readonly lagEvents: number;
  readonly parityMatch: boolean;
  readonly parityDigest?: string;
  readonly cutoverEligible: boolean;
  readonly cutoverDone?: boolean;
  readonly error?: string;
}

export interface CloudLauncherApi {
  getCatalog?(signal?: AbortSignal): Promise<CloudManifest>;
  probeTarget(targetUrl: string, signal?: AbortSignal): Promise<CloudTargetProbeReport>;
  connectTarget(req: CloudTargetConnectRequest, signal?: AbortSignal): Promise<PinnedCloudTarget>;
  askLeadToDeploy?(prompt: string, signal?: AbortSignal): Promise<{ readonly messageId?: string }>;
  listProviderStatuses?(signal?: AbortSignal): Promise<readonly CloudProviderTileStatus[]>;
  startInlineMirror?(
    req: { readonly targetUrl: string; readonly transferSecrets: boolean },
    signal?: AbortSignal,
  ): Promise<CloudLauncherMigrationSnapshot>;
  cutoverInline?(
    req: { readonly targetUrl: string; readonly transferSecrets: boolean },
    signal?: AbortSignal,
  ): Promise<CloudLauncherMigrationSnapshot>;
}

export interface CloudLauncherOptions {
  readonly api?: CloudLauncherApi;
  readonly client?: ImpClient;
  readonly manifest?: CloudManifest;
  readonly demoMode?: boolean;
  readonly hasLocalState?: boolean;
  readonly initialStep?: CloudLauncherStep;
  readonly initialTargetUrl?: string;
  readonly providerStatuses?: readonly CloudProviderTileStatus[];
  readonly providerSetupApi?: ProviderSetupApi;
  readonly pollIntervalMs?: number;
  readonly maxPollAttempts?: number;
  readonly fetchFn?: typeof fetch;
  readonly onConnected?: (target: PinnedCloudTarget) => void;
  readonly onOpenProviders?: (providerId: string) => void;
  readonly onOpenMigration?: (ctx: { readonly targetUrl: string; readonly transferSecrets: boolean }) => void;
  readonly onOpenExternal?: (url: string) => void;
  readonly onDeployWithLead?: (providerId: CloudProviderId, prompt: string, command: string) => void | Promise<void>;
  readonly copyText?: (text: string) => Promise<void>;
  readonly onClose?: () => void;
  readonly signal?: AbortSignal;
}

export interface MountedCloudLauncher {
  readonly element: ImpDrawer;
  open(step?: CloudLauncherStep): void;
  close(): void;
  setStep(step: CloudLauncherStep): void;
  getStep(): CloudLauncherStep;
  isOpen(): boolean;
  getLaunchUrl(providerId: CloudProviderId): string;
  getDeployCommand(providerId: CloudProviderId): string;
  getSelection(providerId: CloudProviderId): Required<Omit<CloudLaunchSelection, 'extraParams'>>;
  getConnectedTarget(): PinnedCloudTarget | null;
  isTransferSecretsSelected(): boolean;
  dispose(): void;
}

export interface CloudWelcomeCardOptions {
  readonly title?: string;
  readonly subtitle?: string;
  readonly onTryDemo: () => void | Promise<void>;
  readonly onOpenCloudLauncher: () => void | Promise<void>;
  readonly signal?: AbortSignal;
}

export interface DemoCloudPillOptions {
  readonly onOpenCloudLauncher: () => void | Promise<void>;
  readonly onResetDemo?: () => void | Promise<void>;
  readonly signal?: AbortSignal;
}

export interface CloudProviderCardsOptions {
  readonly manifest: CloudManifest;
  readonly selections?: Partial<Record<CloudProviderId, CloudLaunchSelection>>;
  readonly selectedProvider?: CloudProviderId | null;
  readonly onSelectProvider?: (providerId: CloudProviderId | null) => void;
  readonly onSelectionChange?: (
    providerId: CloudProviderId,
    next: Required<Omit<CloudLaunchSelection, 'extraParams'>>,
  ) => void;
  readonly onLaunch?: (providerId: CloudProviderId, command: string) => void;
  readonly onDeployWithLead?: (providerId: CloudProviderId, prompt: string, command: string) => void | Promise<void>;
  readonly copyText?: (text: string) => Promise<void>;
  readonly demoMode?: boolean;
  readonly signal?: AbortSignal;
}

export const CLOUD_PROVIDER_ORDER: readonly CloudProviderId[] = ['aws', 'gcp', 'azure'];

export const CLOUD_PROVIDER_TILES: readonly { readonly id: string; readonly label: string; readonly hint: string }[] = [
  { id: 'claude', label: 'Claude', hint: 'API key or loopback OAuth' },
  { id: 'codex', label: 'Codex', hint: 'API key or device-code OAuth' },
  { id: 'agy', label: 'AGY', hint: 'Loopback OAuth via ACP' },
  { id: 'gemini', label: 'Gemini', hint: 'API key or loopback OAuth' },
  { id: 'more', label: '+ More Providers', hint: 'OpenCode & custom runtimes' },
];

export const CLOUD_LAUNCHER_STEPS: readonly { readonly step: CloudLauncherStep; readonly label: string }[] = [
  { step: 1, label: 'Choose Cloud' },
  { step: 2, label: 'Connect' },
  { step: 3, label: 'Providers' },
  { step: 4, label: 'Open' },
];

const ALLOWED_LAUNCH_HOSTS: Readonly<Record<CloudProviderId, string>> = {
  aws: 'console.aws.amazon.com',
  gcp: 'console.cloud.google.com',
  azure: 'portal.azure.com',
};

const ALLOWED_PLACEHOLDERS: ReadonlySet<string> = new Set([
  'region',
  'template_url_encoded',
  'postgres_mode',
  'instance_type',
]);

const CLOUD_LAUNCH_SCRIPT_URL = 'https://raw.githubusercontent.com/danielsuo/impromptu/main/tools/deploy/cloud/launch.sh';
const ALLOWED_SCRIPT_PLACEHOLDERS: ReadonlySet<string> = new Set([
  'region',
  'postgres_mode',
  'instance_type',
  'connect_mode',
]);
const ALLOWED_SCRIPT_PREFIX_RE = /^(?:curl -fsSL https:\/\/(?:raw\.githubusercontent\.com|github\.com)\/danielsuo\/impromptu\/[A-Za-z0-9._/-]+\/launch\.sh \| bash -s --|\.\/tools\/deploy\/cloud\/(?:(?:aws|gcp|azure)\/)?launch\.sh)(?: |$)/;
const SAFE_SCRIPT_ARG_RE = /^[A-Za-z0-9._-]{1,64}$/;
const SAFE_SCRIPT_TAIL_RE = /^[A-Za-z0-9._/= -]*$/;
const FORBIDDEN_CONSOLE_URL_RE = /(?:cloudshell|s3\.amazonaws\.com|portal\.azure\.com|console\.aws\.amazon\.com)/i;
const DEFAULT_SCRIPT_COMMAND_TEMPLATES: Readonly<Record<CloudProviderId, string>> = {
  aws: `curl -fsSL ${CLOUD_LAUNCH_SCRIPT_URL} | bash -s -- --provider aws --region {region} --postgres-mode {postgres_mode} --instance-type {instance_type} --connect-mode {connect_mode}`,
  gcp: `curl -fsSL ${CLOUD_LAUNCH_SCRIPT_URL} | bash -s -- --provider gcp --region {region} --postgres-mode {postgres_mode} --connect-mode {connect_mode}`,
  azure: `curl -fsSL ${CLOUD_LAUNCH_SCRIPT_URL} | bash -s -- --provider azure --region {region} --postgres-mode {postgres_mode} --instance-type {instance_type} --connect-mode {connect_mode}`,
};

const SECRET_KEY_RE = /(?:auth[_-]?key|api[_-]?key|secret|password|passwd|pwd|token|pair(?:ing)?|database[_-]?url|db[_-]?url|dsn|private[_-]?key|credential|bearer|access[_-]?key|session[_-]?key|master[_-]?password|admin[_-]?password)/i;
const SECRET_VALUE_RE = /(?:tskey-|postgres(?:ql)?:\/\/|mysql:\/\/|redis:\/\/|sk-[A-Za-z0-9_-]{8,}|ghp_[A-Za-z0-9]{8,}|AIza[A-Za-z0-9_-]{10,}|AKIA[0-9A-Z]{12,}|\bbearer\s+)/i;
const SAFE_PARAM_VALUE_RE = /^[A-Za-z0-9._:@-]{1,128}$/;
const CTRL_OR_WS_RE = /[\x00-\x20\x7f]/;
const PLACEHOLDER_RE = /\{([^{}]+)\}/g;

const pSpec = (
  type: string,
  secret: boolean,
  urlParam: string | null = null,
  extra?: Partial<Omit<CloudParameterSpec, 'type' | 'secret' | 'url_param'>>,
): CloudParameterSpec => ({ type, secret, url_param: urlParam, ...extra });

/**
 * Static offline catalog mirroring `tools/deploy/cloud/manifest.json` (used in zero-backend `demoMode`
 * so `Try Demo` and the Cloud Setup Drawer issue zero external requests).
 */
export const DEFAULT_CLOUD_MANIFEST: CloudManifest = {
  schema_version: 1,
  release_tag: 'v0.0.1',
  eligibility_disclaimer: 'Free for 1 always-on instance per eligible account; verify active free-tier eligibility in your cloud billing console.',
  connect_modes: [
    {
      id: 'tailscale',
      label: 'Tailscale (0 public ports, recommended)',
      default: true,
      open_inbound_ports: [],
      auth_key_url: 'https://login.tailscale.com/admin/settings/keys',
      dns_admin_url: 'https://login.tailscale.com/admin/dns',
    },
    {
      id: 'pairing',
      label: 'One-time pairing link (no extra account)',
      default: false,
      open_inbound_ports: [80, 443],
      pairing_ttl_secs: 900,
      max_failed_attempts: 5,
    },
  ],
  providers: {
    aws: {
      id: 'aws',
      name: 'AWS Free Tier',
      badge: '12 mo free',
      free_tier_expires_months: 12,
      egress_cap_mb: 0,
      egress_conserve_default: false,
      template_path: 'tools/deploy/cloud/aws/cloudformation.yaml',
      template_url: 'https://impromptu-cloud-templates.s3.amazonaws.com/v0.0.1/cloudformation.yaml',
      launch_url_template: 'https://console.aws.amazon.com/cloudformation/home?region={region}#/stacks/quickcreate?templateURL={template_url_encoded}&stackName=impromptu&param_PostgresMode={postgres_mode}&param_InstanceType={instance_type}',
      default_launch_url: 'https://console.aws.amazon.com/cloudformation/home#/stacks/quickcreate?templateURL=https%3A%2F%2Fimpromptu-cloud-templates.s3.amazonaws.com%2Fv0.0.1%2Fcloudformation.yaml&stackName=impromptu&param_PostgresMode=local&param_InstanceType=t3.micro',
      default_region: 'us-east-1',
      regions: ['us-east-1', 'us-east-2', 'us-west-1', 'us-west-2', 'eu-west-1', 'eu-central-1', 'ap-northeast-1', 'ap-southeast-1'],
      compute: {
        default_sku: 't3.micro',
        allowed_skus: ['t3.micro', 't2.micro', 't4g.micro'],
        ram_mib: 1024,
        disk_type: 'gp3',
        disk_size_gb: 30,
        disk_class: 'ssd',
      },
      postgres_modes: [
        { id: 'local', label: 'Local tuned PG 16 (1 GiB)', default: true },
        { id: 'rds', label: 'Free-Tier RDS PG 16 (20 GiB, private)', default: false, default_sku: 'db.t4g.micro', allowed_skus: ['db.t4g.micro', 'db.t3.micro'], storage_gb: 20, autogrow: false },
      ],
      budget_alert: {
        amount_usd: 1.0,
        thresholds: [
          { percent: 80, type: 'ACTUAL' },
          { percent: 100, type: 'FORECASTED' },
        ],
      },
      eligibility_summary: '12 months from AWS account creation on the classic Free Tier (750 h/mo EC2, 30 GiB EBS, 750 h/mo 1 IPv4; optional 750 h/mo RDS + 20 GiB). Credit-based Free Plan accounts draw down promotional credits (up to 6 months). Roughly $10-13/mo after month 12 (plus $14-16/mo with RDS).',
      teardown_hint: 'Delete the CloudFormation stack (set RetainStorageOnDelete=false to also delete the root EBS volume and skip the final RDS snapshot).',
      parameters: {
        InstanceType: pSpec('string', false, 'param_InstanceType', { default: 't3.micro', allowed: ['t3.micro', 't2.micro', 't4g.micro'] }),
        UbuntuAmiId: pSpec('string', false, null, { default: '/aws/service/canonical/ubuntu/server/24.04/stable/current/amd64/hvm/ebs-gp3/ami-id' }),
        UbuntuArm64AmiId: pSpec('string', false, null, { default: '/aws/service/canonical/ubuntu/server/24.04/stable/current/arm64/hvm/ebs-gp3/ami-id' }),
        PostgresMode: pSpec('string', false, 'param_PostgresMode', { default: 'local', allowed: ['local', 'rds'] }),
        RdsInstanceClass: pSpec('string', false, 'param_RdsInstanceClass', { default: 'db.t4g.micro', allowed: ['db.t4g.micro', 'db.t3.micro'] }),
        RdsMasterPassword: pSpec('string', true, null, { default: '' }),
        TailscaleAuthKey: pSpec('string', true, null, { default: '' }),
        TailscaleHostname: pSpec('string', false, 'param_TailscaleHostname', { default: 'imp' }),
        TailscaleOwnerLogin: pSpec('string', false, 'param_TailscaleOwnerLogin', { default: '' }),
        DomainName: pSpec('string', false, 'param_DomainName', { default: '' }),
        BudgetAlertEmail: pSpec('string', false, null, { default: '' }),
        RetainStorageOnDelete: pSpec('string', false, 'param_RetainStorageOnDelete', { default: 'true', allowed: ['true', 'false'] }),
      },
    },
    gcp: {
      id: 'gcp',
      name: 'GCP Always-Free',
      badge: 'Always Free · 1 GB/mo egress',
      free_tier_expires_months: 0,
      egress_cap_mb: 1024,
      egress_warning_mb: 750,
      egress_conserve_mb: 900,
      egress_conserve_default: true,
      template_path: 'tools/deploy/cloud/gcp/main.tf',
      launch_url_template: 'https://console.cloud.google.com/cloudshell/open?cloudshell_git_repo=https%3A%2F%2Fgithub.com%2Fdanielsuo%2Fimpromptu&cloudshell_git_branch=main&cloudshell_working_dir=tools%2Fdeploy%2Fcloud%2Fgcp&cloudshell_tutorial=cloudshell-tutorial.md',
      default_launch_url: 'https://console.cloud.google.com/cloudshell/open?cloudshell_git_repo=https%3A%2F%2Fgithub.com%2Fdanielsuo%2Fimpromptu&cloudshell_git_branch=main&cloudshell_working_dir=tools%2Fdeploy%2Fcloud%2Fgcp&cloudshell_tutorial=cloudshell-tutorial.md',
      default_region: 'us-west1',
      regions: ['us-west1', 'us-central1', 'us-east1'],
      compute: {
        default_sku: 'e2-micro',
        allowed_skus: ['e2-micro'],
        ram_mib: 1024,
        disk_type: 'pd-standard',
        disk_size_gb: 30,
        disk_class: 'hdd',
      },
      postgres_modes: [
        { id: 'local', label: 'Local tuned PG 16 (1 GiB)', default: true },
        { id: 'external', label: 'External Postgres URL (TLS required)', default: false },
      ],
      budget_alert: {
        amount_usd: 1.0,
        thresholds: [
          { percent: 50, type: 'CURRENT_SPEND' },
          { percent: 80, type: 'CURRENT_SPEND' },
          { percent: 100, type: 'CURRENT_SPEND' },
        ],
      },
      eligibility_summary: 'Always Free (1 non-preemptible e2-micro/mo, 30 GB-mo pd-standard in us-west1/us-central1/us-east1, 1 GB/mo North America egress excluding China and Australia). Requires a billing account on file; egress above 1 GB/mo is billed (~$0.08-$0.12/GB). No Always-Free Cloud SQL tier.',
      teardown_hint: 'Run `terraform destroy` in tools/deploy/cloud/gcp (set retain_storage_on_delete=false to also delete the boot disk).',
      parameters: {
        project_id: pSpec('string', false, null, { required: true }),
        instance_name: pSpec('string', false, null, { default: 'impromptu' }),
        region: pSpec('string', false, null, { default: 'us-west1', allowed: ['us-west1', 'us-central1', 'us-east1'] }),
        zone: pSpec('string', false, null, { default: '' }),
        machine_type: pSpec('string', false, null, { default: 'e2-micro' }),
        boot_disk_type: pSpec('string', false, null, { default: 'pd-standard' }),
        boot_disk_size_gb: pSpec('number', false, null, { default: 30, max: 30 }),
        boot_image: pSpec('string', false, null, { default: 'projects/ubuntu-os-cloud/global/images/family/ubuntu-2404-lts-amd64' }),
        network_tier: pSpec('string', false, null, { default: 'STANDARD', allowed: ['STANDARD', 'PREMIUM'] }),
        allow_paid_sku: pSpec('bool', false, null, { default: false }),
        retain_storage_on_delete: pSpec('bool', false, null, { default: true }),
        postgres_mode: pSpec('string', false, null, { default: 'local', allowed: ['local', 'external'] }),
        database_url: pSpec('string', true, null, { default: '' }),
        tailscale_auth_key: pSpec('string', true, null, { default: '' }),
        tailscale_hostname: pSpec('string', false, null, { default: 'imp' }),
        tailscale_owner_login: pSpec('string', false, null, { default: '' }),
        domain_name: pSpec('string', false, null, { default: '' }),
        billing_account_id: pSpec('string', false, null, { default: '' }),
        budget_alert_email: pSpec('string', false, null, { default: '' }),
        release_tag: pSpec('string', false, null, { default: '' }),
        cloud_bundle_sha256: pSpec('string', false, null, { default: '' }),
      },
    },
    azure: {
      id: 'azure',
      name: 'Azure Free Tier',
      badge: '12 mo free',
      free_tier_expires_months: 12,
      egress_cap_mb: 15360,
      egress_conserve_default: false,
      template_path: 'tools/deploy/cloud/azure/azuredeploy.json',
      template_url: 'https://impromptu-cloud-templates.s3.amazonaws.com/v0.0.1/azuredeploy.json',
      source_template_path: 'tools/deploy/cloud/azure/main.bicep',
      ui_definition_path: 'tools/deploy/cloud/azure/createUiDefinition.json',
      launch_url_template: 'https://portal.azure.com/#create/Microsoft.Template/uri/https%3A%2F%2Fraw.githubusercontent.com%2Fdanielsuo%2Fimpromptu%2Fmain%2Ftools%2Fdeploy%2Fcloud%2Fazure%2Fazuredeploy.json/createUIDefinitionUri/https%3A%2F%2Fraw.githubusercontent.com%2Fdanielsuo%2Fimpromptu%2Fmain%2Ftools%2Fdeploy%2Fcloud%2Fazure%2FcreateUiDefinition.json',
      default_launch_url: 'https://portal.azure.com/#create/Microsoft.Template/uri/https%3A%2F%2Fraw.githubusercontent.com%2Fdanielsuo%2Fimpromptu%2Fmain%2Ftools%2Fdeploy%2Fcloud%2Fazure%2Fazuredeploy.json/createUIDefinitionUri/https%3A%2F%2Fraw.githubusercontent.com%2Fdanielsuo%2Fimpromptu%2Fmain%2Ftools%2Fdeploy%2Fcloud%2Fazure%2FcreateUiDefinition.json',
      default_region: 'eastus',
      regions: ['eastus', 'eastus2', 'westus2', 'westus3', 'centralus', 'westeurope', 'northeurope', 'southeastasia'],
      compute: {
        default_sku: 'Standard_B1s',
        allowed_skus: ['Standard_B1s', 'Standard_B2pts_v2', 'Standard_B2ats_v2'],
        ram_mib: 1024,
        disk_type: 'Premium_LRS',
        disk_tier: 'P6',
        disk_size_gb: 64,
        disk_class: 'ssd',
      },
      postgres_modes: [
        { id: 'local', label: 'Local tuned PG 16 (1 GiB)', default: true },
        { id: 'flexible', label: 'Free-Tier Flexible PG 16 (32 GiB, B1ms)', default: false, default_sku: 'Standard_B1ms', allowed_skus: ['Standard_B1ms'], storage_gb: 32, autogrow: false },
      ],
      budget_alert: {
        amount_usd: 1.0,
        thresholds: [
          { percent: 80, type: 'Actual' },
          { percent: 100, type: 'Forecasted' },
        ],
      },
      eligibility_summary: '12 months from Azure Free Account signup (750 h/mo Standard_B1s, 2 x 64 GiB P6 Premium_LRS SSD, 750 h/mo 1 public IPv4, 15 GB/mo egress; optional 750 h/mo Standard_B1ms Flexible PG + 32 GiB). Roughly $9-12/mo after month 12 (plus $13-16/mo with Flexible Server). Opt-in private-vnet adds ~$0.50/mo for a Private DNS Zone.',
      teardown_hint: 'Delete the Azure resource group (`az group delete --name <rg>`); set osDiskDeleteOption=Delete if deleting only the VM.',
      parameters: {
        location: pSpec('string', false, null, { default_expr: 'resourceGroup().location' }),
        vmName: pSpec('string', false, null, { default: 'impromptu' }),
        vmSize: pSpec('string', false, null, { default: 'Standard_B1s', allowed: ['Standard_B1s', 'Standard_B2pts_v2', 'Standard_B2ats_v2'] }),
        osDiskSizeGB: pSpec('int', false, null, { default: 64, min: 30, max: 64 }),
        osDiskStorageAccountType: pSpec('string', false, null, { default: 'Premium_LRS', allowed: ['Premium_LRS'] }),
        osDiskDeleteOption: pSpec('string', false, null, { default: 'Detach', allowed: ['Detach', 'Delete'] }),
        postgresMode: pSpec('string', false, null, { default: 'local', allowed: ['local', 'flexible'] }),
        flexibleNetworkMode: pSpec('string', false, null, { default: 'vm-ip-only', allowed: ['vm-ip-only', 'private-vnet'] }),
        postgresAdminPassword: pSpec('securestring', true, null, { default: '' }),
        tailscaleAuthKey: pSpec('securestring', true, null, { default: '' }),
        tailscaleHostname: pSpec('string', false, null, { default: 'imp' }),
        tailscaleOwnerLogin: pSpec('string', false, null, { default: '' }),
        domainName: pSpec('string', false, null, { default: '' }),
        budgetAlertEmail: pSpec('string', false, null, { default: '' }),
        budgetStartDate: pSpec('string', false, null, { default_expr: "utcNow('yyyy-MM-01')" }),
        adminPublicKey: pSpec('string', false, null, { default: '' }),
      },
    },
  },
};

type Rec = Record<string, unknown>;
const isObj = (v: unknown): v is Rec => Boolean(v) && typeof v === 'object' && !Array.isArray(v);
const isStr = (v: unknown): v is string => typeof v === 'string';
const isNum = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);

const CLOUD_STYLES = `@layer widgets{
imp-drawer.imp-wb-cloud-drawer{--_cloud-offset:max(var(--_drw-vv-top,0px),var(--_cloud-top,0px));inset-block-start:var(--_cloud-offset);max-block-size:calc(var(--_drw-vv-h,calc(100dvb - var(--imp-inset-kb,0px))) - max(0px,var(--_cloud-offset) - var(--_drw-vv-top,0px)))}
imp-drawer.imp-wb-cloud-drawer[data-below-topbar='1']{padding-block-start:var(--imp-space-4)}
.imp-wb-cloud,.imp-wb-cloud-wrap,.imp-wb-cloud-col,.imp-wb-cloud-card,.imp-wb-cloud-field{display:flex;flex-direction:column;min-inline-size:0;box-sizing:border-box}
.imp-wb-cloud,.imp-wb-cloud-wrap{gap:var(--imp-space-3);inline-size:100%;max-inline-size:100%}
.imp-wb-cloud{padding-block-start:var(--imp-space-2);container-type:inline-size;container-name:imp-wb-cloud}
.imp-wb-cloud-col{gap:var(--imp-space-2)}
.imp-wb-cloud-field{gap:var(--imp-space-1)}
.imp-wb-cloud-field>imp-select{inline-size:100%}
.imp-wb-cloud-row,.imp-wb-cloud-sb,.imp-wb-cloud-actions{display:flex;flex-wrap:wrap;align-items:center;gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-cloud-sb{justify-content:space-between}
.imp-wb-cloud-switch-row{display:flex;flex-wrap:nowrap;align-items:center;justify-content:space-between;gap:var(--imp-space-3);min-inline-size:0}
.imp-wb-cloud-switch-row>.imp-wb-cloud-copy{flex:1 1 0;min-inline-size:0}
.imp-wb-cloud-switch-row>imp-switch{flex:0 0 auto}
.imp-wb-cloud-row>imp-input{flex:1 1 14rem;min-inline-size:0}
.imp-wb-cloud-card{gap:var(--imp-space-2);padding:var(--imp-space-3);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-md);background:var(--imp-surface-1)}
.imp-wb-cloud-pick{appearance:none;inline-size:100%;align-items:stretch;font-family:inherit;color:inherit;text-align:start;cursor:pointer;touch-action:manipulation;justify-content:space-between}
.imp-wb-cloud-pick-cta{font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-medium);color:var(--imp-accent-text);white-space:nowrap}
.imp-wb-cloud-card-sub{gap:var(--imp-space-1);background:var(--imp-surface-2);padding:var(--imp-space-2);border-radius:var(--imp-radius-sm)}
.imp-wb-cloud-grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(15rem,100%),1fr));gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-cloud-metrics{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(10.5rem,100%),1fr));gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-cloud-steps{display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:var(--imp-space-1);list-style:none;margin:0;padding:0;min-inline-size:0}
.imp-wb-cloud-steps>li{display:flex;min-inline-size:0}
.imp-wb-cloud-step-btn,.imp-wb-cloud-seg-btn{appearance:none;display:inline-flex;align-items:center;justify-content:center;gap:var(--imp-space-1);min-inline-size:0;min-block-size:var(--imp-control-sm);padding:var(--imp-space-1) var(--imp-space-2);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-sm);background:var(--imp-surface-2);color:var(--imp-fg-muted);font-family:inherit;font-size:var(--imp-fs-2xs);font-weight:var(--imp-fw-medium);text-align:center;cursor:pointer;touch-action:manipulation;box-sizing:border-box;overflow-wrap:anywhere}
.imp-wb-cloud-step-btn{inline-size:100%;block-size:100%}
.imp-wb-cloud-step-btn[data-state='active'],.imp-wb-cloud-seg-btn[aria-pressed='true']{border-color:var(--imp-accent);background:var(--imp-accent-soft);color:var(--imp-on-accent-soft);font-weight:var(--imp-fw-semibold)}
.imp-wb-cloud-step-btn[data-state='done']{border-color:var(--imp-ok);background:var(--imp-ok-soft);color:var(--imp-on-ok-soft)}
.imp-wb-cloud-seg{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:var(--imp-space-1);min-inline-size:0}
.imp-wb-cloud-title{margin:0;font-size:var(--imp-fs-sm);font-weight:var(--imp-fw-semibold);color:var(--imp-fg)}
.imp-wb-cloud-label{font-size:var(--imp-fs-2xs);font-weight:var(--imp-fw-medium);color:var(--imp-fg-muted)}
.imp-wb-cloud-copy{margin:0;font-size:var(--imp-fs-xs);color:var(--imp-fg-muted);overflow-wrap:anywhere}
.imp-wb-cloud-val{font-size:var(--imp-fs-sm);font-weight:var(--imp-fw-semibold);color:var(--imp-fg);font-variant-numeric:tabular-nums;overflow-wrap:anywhere}
.imp-wb-cloud-mono{margin:0;font-family:var(--imp-font-mono);font-size:var(--imp-fs-2xs);color:var(--imp-fg-muted);overflow-wrap:anywhere;word-break:break-all;direction:ltr;unicode-bidi:isolate}
.imp-wb-cloud-ltr{direction:ltr;unicode-bidi:isolate}
.imp-wb-cloud-link{display:inline-flex;align-items:center;gap:var(--imp-space-1);font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-medium);color:var(--imp-accent-text);text-decoration:none;border-radius:var(--imp-radius-xs);overflow-wrap:anywhere}
.imp-wb-cloud-link:hover,.imp-wb-cloud-link:focus-visible{text-decoration:underline}
.imp-wb-cloud-cta{appearance:none;display:inline-flex;align-items:center;justify-content:center;gap:var(--imp-space-1);min-block-size:var(--imp-control-sm);padding:var(--imp-space-1) var(--imp-space-3);border:var(--imp-border-width) solid var(--imp-accent);border-radius:var(--imp-radius-sm);background:var(--imp-accent);color:var(--imp-accent-fg);font-family:inherit;font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-semibold);text-decoration:none;cursor:pointer;box-sizing:border-box;touch-action:manipulation}
.imp-wb-cloud-cta:disabled{opacity:.6;cursor:not-allowed}
.imp-wb-cloud-cmd{margin:0;padding:var(--imp-space-2);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-sm);background:var(--imp-surface-2);color:var(--imp-fg);font-family:var(--imp-font-mono);font-size:var(--imp-fs-2xs);line-height:var(--imp-lh-code);white-space:pre-wrap;overflow-wrap:anywhere;word-break:break-word;user-select:all;direction:ltr;unicode-bidi:isolate;box-sizing:border-box;min-inline-size:0}
.imp-wb-cloud-cmd>code{font:inherit;color:inherit}
.imp-wb-cloud-step-btn:focus-visible,.imp-wb-cloud-seg-btn:focus-visible,.imp-wb-cloud-cta:focus-visible,.imp-wb-cloud-link:focus-visible,.imp-wb-cloud-pick:focus-visible,.imp-wb-cloud-details>summary:focus-visible{outline:2px solid var(--imp-focus-ring);outline-offset:2px}
.imp-wb-cloud-details{font-size:var(--imp-fs-2xs);color:var(--imp-fg-muted);min-inline-size:0}
.imp-wb-cloud-details>summary{cursor:pointer;font-weight:var(--imp-fw-medium);color:var(--imp-fg);border-radius:var(--imp-radius-xs)}
.imp-wb-cloud-list{list-style:none;margin:0;padding:0;display:flex;flex-direction:column;gap:var(--imp-space-1);min-inline-size:0}
.imp-wb-cloud-welcome{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:var(--imp-space-3);padding:var(--imp-space-3);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-md);background:var(--imp-surface-1);box-sizing:border-box}
.imp-wb-cloud-pill{display:inline-flex;align-items:center;gap:var(--imp-space-1);min-inline-size:0;max-inline-size:100%;flex-shrink:1}
.imp-wb-cloud-pill>imp-button{white-space:nowrap;min-inline-size:0;gap:var(--imp-space-1)}
.imp-wb-cloud-pill-text{white-space:nowrap;overflow:hidden;text-overflow:ellipsis;min-inline-size:0}
.imp-wb-cloud-pill-arrow{flex:0 0 auto;hanging-punctuation:none}
@media (hover:hover) and (pointer:fine){
.imp-wb-cloud-cta:hover{background:var(--imp-accent-hover);border-color:var(--imp-accent-hover)}
.imp-wb-cloud-pick:hover{background:var(--imp-surface-2);border-color:var(--imp-accent)}
}
@container imp-wb-cloud (max-inline-size:40rem){
.imp-wb-cloud-steps{grid-template-columns:repeat(2,minmax(0,1fr))}
.imp-wb-cloud-seg{grid-template-columns:1fr}
.imp-wb-cloud-metrics{grid-template-columns:repeat(2,minmax(0,1fr))}
.imp-wb-cloud-row>imp-input{flex:1 1 100%;inline-size:100%}
}
@container imp-wb-cloud (max-inline-size:22rem){
.imp-wb-cloud-metrics{grid-template-columns:1fr}
}
@media (max-width:767.98px){
.imp-wb-cloud-steps{grid-template-columns:repeat(2,minmax(0,1fr))}
.imp-wb-cloud-seg{grid-template-columns:1fr}
.imp-wb-cloud-row>imp-input{flex:1 1 100%;inline-size:100%}
.imp-wb-cloud-pill-full{display:none}
}
@media (any-pointer:coarse){
.imp-wb-cloud-step-btn,.imp-wb-cloud-seg-btn,.imp-wb-cloud-cta,.imp-wb-cloud-link,.imp-wb-cloud imp-button,.imp-wb-cloud-drawer imp-button,.imp-wb-cloud imp-input,.imp-wb-cloud-drawer imp-input,.imp-wb-cloud imp-select,.imp-wb-cloud-drawer imp-select{min-block-size:var(--imp-touch-min);min-inline-size:var(--imp-touch-min)}
.imp-wb-cloud-details>summary{min-block-size:var(--imp-touch-min);min-inline-size:var(--imp-touch-min);padding-block:var(--imp-space-2);align-content:center;box-sizing:border-box}
}
@media (forced-colors:active){
.imp-wb-cloud-card,.imp-wb-cloud-step-btn,.imp-wb-cloud-seg-btn,.imp-wb-cloud-cta,.imp-wb-cloud-welcome{border-color:CanvasText}
.imp-wb-cloud-pick{border-color:ButtonText}
.imp-wb-cloud-cta,.imp-wb-cloud-step-btn[data-state='active'],.imp-wb-cloud-seg-btn[aria-pressed='true']{forced-color-adjust:none;background:Highlight;color:HighlightText;border-color:Highlight}
.imp-wb-cloud-step-btn[data-state='done']{border-color:Highlight}
.imp-wb-cloud-link,.imp-wb-cloud-pick-cta{color:LinkText}
.imp-wb-cloud-step-btn:focus-visible,.imp-wb-cloud-seg-btn:focus-visible,.imp-wb-cloud-cta:focus-visible,.imp-wb-cloud-link:focus-visible,.imp-wb-cloud-pick:focus-visible,.imp-wb-cloud-details>summary:focus-visible{outline:2px solid Highlight;outline-offset:2px}
}}`;

const styledDocs = new WeakSet<Document>();

/** Installs shared lazy Cloud UI styles via `adoptedStyleSheets` (0 B cold-root CSS). */
export function ensureCloudStyles(doc: Document): void {
  if (styledDocs.has(doc)) return;
  const Ctor = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
  if (Ctor && Array.isArray(doc.adoptedStyleSheets)) {
    try {
      const sh = new Ctor();
      sh.replaceSync(CLOUD_STYLES);
      doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, sh];
      styledDocs.add(doc);
    } catch { /* non-browser DOM shim */ }
  }
}

/** Canonical host command executor principal (`imp agent --name lead` and colocated `imp ui`). */
const CLOUD_COMMAND_TARGET = 'agent:lead';

const hasCloudDirectStoreHint = (): boolean =>
  Boolean((globalThis as Record<string, unknown>)['__impDirectStoreConfig'])
  || (typeof document !== 'undefined' && Boolean(document.querySelector?.('meta[name="imp-static-shell"][content="1"]')));

const unwrapEnvelope = <T>(raw: unknown, key: string): T =>
  (isObj(raw) && key in raw ? raw[key] : raw) as T;

/** Resolves an active Direct-Store binding lazily when running in static/Direct-Store mode. */
export async function resolveCloudDirectStore(client: ImpClient, signal?: AbortSignal) {
  const isStatic = typeof document !== 'undefined' && Boolean(document.querySelector?.('meta[name="imp-static-shell"][content="1"]'));
  if (!hasCloudDirectStoreHint()) return null;
  const ds = await import('./direct_store.js');
  const b = ds.getDirectStoreBinding(client)
    ?? (isStatic ? await ds.resolveDirectStoreBinding(client, { probe: true, basePath: client.baseUrl }, signal) : null);
  return b ? { ds, b } : null;
}

/** Validates a strict `https://` URL without whitespace, control chars, or userinfo. */
export function sanitizeStrictHttpsUrl(raw: string | null | undefined): string | null {
  const s = raw?.trim() ?? '';
  if (!s.startsWith('https://') || CTRL_OR_WS_RE.test(s)) return null;
  try {
    const u = new URL(s);
    if (u.protocol !== 'https:' || u.username || u.password || !u.hostname) return null;
    return u.toString();
  } catch {
    return null;
  }
}

/** Strips passwords, userinfo secrets, and secret-bearing query/fragment values from a URI. */
export function redactCloudUri(raw: string): string {
  const s = raw.trim();
  if (!s) return '';
  if (s.startsWith('sqlite://')) return s.split(/[?#]/)[0] ?? s;
  try {
    const u = new URL(s);
    if (u.password) u.password = '';
    if (u.protocol === 'https:' || u.protocol === 'http:') {
      u.username = '';
      u.password = '';
    }
    const keys = [...u.searchParams.keys()];
    for (const k of keys) {
      const v = u.searchParams.get(k) ?? '';
      if (SECRET_KEY_RE.test(k) || SECRET_VALUE_RE.test(v)) u.searchParams.delete(k);
    }
    u.hash = '';
    const out = u.toString();
    return u.pathname === '/' && !u.search ? out.replace(/\/$/, '') : out;
  } catch {
    return '[redacted-uri]';
  }
}

/** Parses a Mode A `https://` URL, Mode B `https://host/?pair=<token>` link, or optional PG DSN. */
export function parseCloudTargetInput(
  raw: string,
  opts?: { readonly allowPostgresDsn?: boolean },
): { readonly ok: true; readonly value: ParsedCloudTarget } | { readonly ok: false; readonly error: string } {
  const s = raw.trim();
  if (!s) return { ok: false, error: 'Enter your cloud instance HTTPS URL or pairing link.' };
  if (s.length > 2048 || CTRL_OR_WS_RE.test(s)) {
    return { ok: false, error: 'Target URL must be a single line without spaces or control characters.' };
  }
  if (s.startsWith('postgres://') || s.startsWith('postgresql://')) {
    if (!opts?.allowPostgresDsn) {
      return { ok: false, error: 'Enter an https:// Impromptu URL or pairing link.' };
    }
    try {
      const u = new URL(s);
      if (!u.hostname) return { ok: false, error: 'PostgreSQL DSN must include a hostname.' };
      return { ok: true, value: { kind: 'postgres', targetUrl: s, displayUrl: redactCloudUri(s) } };
    } catch {
      return { ok: false, error: 'Invalid PostgreSQL DSN.' };
    }
  }
  if (!s.startsWith('https://')) {
    return { ok: false, error: 'Target URL must start with https:// (plain HTTP is not allowed).' };
  }
  let u: URL;
  try {
    u = new URL(s);
  } catch {
    return { ok: false, error: 'Target URL could not be parsed.' };
  }
  if (u.protocol !== 'https:' || !u.hostname || u.username || u.password) {
    return { ok: false, error: 'Target URL must be a valid https:// origin without embedded credentials.' };
  }
  const pairRaw = u.searchParams.get('pair')?.trim() ?? '';
  if (pairRaw && (pairRaw.length > 256 || CTRL_OR_WS_RE.test(pairRaw))) {
    return { ok: false, error: 'Pairing token in URL is malformed.' };
  }
  const cleanPath = u.pathname === '/' ? '' : u.pathname.replace(/\/+$/, '');
  const targetUrl = `${u.origin}${cleanPath}`;
  return {
    ok: true,
    value: {
      kind: 'https',
      targetUrl,
      displayUrl: targetUrl,
      ...(pairRaw ? { pairingToken: pairRaw } : {}),
    },
  };
}

const safeDecode = (v: string): string => {
  try { return decodeURIComponent(v); } catch { return v; }
};

const checkParamsSecretFree = (params: URLSearchParams): void => {
  for (const [k, v] of params) {
    const dk = safeDecode(k), dv = safeDecode(v);
    if (SECRET_KEY_RE.test(k) || SECRET_KEY_RE.test(dk)) {
      throw Object.assign(new Error(`Forbidden secret parameter '${k}' in cloud launch URL.`), { code: 'E_LAUNCH_URL_SECRET' });
    }
    if (SECRET_VALUE_RE.test(v) || SECRET_VALUE_RE.test(dv)) {
      throw Object.assign(new Error('Forbidden secret-like value in cloud launch URL.'), { code: 'E_LAUNCH_URL_SECRET' });
    }
  }
};

/** Fails closed if a cloud launch URL is non-HTTPS, off-host, has userinfo, or carries any secret. */
export function assertSecretFreeLaunchUrl(rawUrl: string, providerId?: CloudProviderId): string {
  if (!rawUrl.startsWith('https://') || CTRL_OR_WS_RE.test(rawUrl) || rawUrl.includes('{') || rawUrl.includes('}')) {
    throw Object.assign(new Error('Cloud launch URL must be strict https:// with no unresolved placeholders.'), { code: 'E_LAUNCH_URL_INVALID' });
  }
  let u: URL;
  try {
    u = new URL(rawUrl);
  } catch {
    throw Object.assign(new Error('Cloud launch URL is malformed.'), { code: 'E_LAUNCH_URL_INVALID' });
  }
  if (u.protocol !== 'https:' || u.username || u.password) {
    throw Object.assign(new Error('Cloud launch URL must not include embedded credentials.'), { code: 'E_LAUNCH_URL_INVALID' });
  }
  if (providerId && u.hostname !== ALLOWED_LAUNCH_HOSTS[providerId]) {
    throw Object.assign(new Error(`Cloud launch URL host is not allowed for provider '${providerId}'.`), { code: 'E_LAUNCH_URL_INVALID' });
  }
  const decoded = safeDecode(rawUrl);
  if (SECRET_VALUE_RE.test(rawUrl) || SECRET_VALUE_RE.test(decoded)) {
    throw Object.assign(new Error('Cloud launch URL contains a forbidden secret pattern.'), { code: 'E_LAUNCH_URL_SECRET' });
  }
  checkParamsSecretFree(u.searchParams);
  const hashQ = u.hash.indexOf('?');
  if (hashQ >= 0) {
    checkParamsSecretFree(new URLSearchParams(u.hash.slice(hashQ + 1)));
  }
  return rawUrl;
}

/** Validates a raw `tools/deploy/cloud/manifest.json` payload at the API boundary. */
export function parseCloudManifest(raw: unknown): CloudManifest {
  if (!isObj(raw) || raw['schema_version'] !== 1 || !isObj(raw['providers'])) {
    throw Object.assign(new Error('Invalid cloud launch catalog manifest.'), { code: 'E_CLOUD_MANIFEST_INVALID' });
  }
  const provs = raw['providers'];
  const out = {} as Record<CloudProviderId, CloudProviderSpec>;
  for (const id of CLOUD_PROVIDER_ORDER) {
    const p = provs[id];
    if (!isObj(p) || p['id'] !== id || !isStr(p['name']) || (!isStr(p['script_command_template']) && !isStr(p['launch_url_template'])) || !isStr(p['default_region'])) {
      throw Object.assign(new Error(`Cloud manifest missing valid provider '${id}'.`), { code: 'E_CLOUD_MANIFEST_INVALID' });
    }
    const regions = Array.isArray(p['regions']) ? p['regions'].filter((r): r is string => isStr(r) && r.length > 0) : [];
    const pgModes = Array.isArray(p['postgres_modes'])
      ? p['postgres_modes'].filter((m): m is CloudPostgresModeSpec => isObj(m) && isStr(m['id']) && isStr(m['label']) && typeof m['default'] === 'boolean')
      : [];
    const comp = p['compute'];
    if (regions.length === 0 || !regions.includes(p['default_region']) || pgModes.length === 0 || !isObj(comp) || !isStr(comp['default_sku']) || !Array.isArray(comp['allowed_skus'])) {
      throw Object.assign(new Error(`Cloud manifest provider '${id}' has incomplete region/compute/postgres options.`), { code: 'E_CLOUD_MANIFEST_INVALID' });
    }
    const allowedSkus = comp['allowed_skus'].filter((s): s is string => isStr(s) && s.length > 0);
    if (!allowedSkus.includes(comp['default_sku'])) {
      throw Object.assign(new Error(`Cloud manifest provider '${id}' default SKU is not in allowed_skus.`), { code: 'E_CLOUD_MANIFEST_INVALID' });
    }
    const paramsRaw = isObj(p['parameters']) ? p['parameters'] : {};
    const params: Record<string, CloudParameterSpec> = {};
    for (const [k, v] of Object.entries(paramsRaw)) {
      if (!isObj(v) || !isStr(v['type']) || typeof v['secret'] !== 'boolean') continue;
      const urlParam = isStr(v['url_param']) && v['url_param'].length > 0 ? v['url_param'] : null;
      const allowed = Array.isArray(v['allowed']) ? v['allowed'].filter((a): a is string => isStr(a)) : undefined;
      params[k] = {
        type: v['type'],
        secret: v['secret'],
        url_param: urlParam,
        ...(allowed ? { allowed } : {}),
        ...(isStr(v['default']) || isNum(v['default']) || typeof v['default'] === 'boolean' ? { default: v['default'] } : {}),
      };
    }
    const ba = isObj(p['budget_alert']) ? p['budget_alert'] : {};
    const thresholds = Array.isArray(ba['thresholds'])
      ? ba['thresholds'].filter((t): t is CloudBudgetThreshold => isObj(t) && isNum(t['percent']) && isStr(t['type']))
      : [];
    out[id] = {
      id,
      name: p['name'],
      badge: isStr(p['badge']) ? p['badge'] : '',
      free_tier_expires_months: isNum(p['free_tier_expires_months']) ? p['free_tier_expires_months'] : 0,
      egress_cap_mb: isNum(p['egress_cap_mb']) ? p['egress_cap_mb'] : 0,
      ...(isNum(p['egress_warning_mb']) ? { egress_warning_mb: p['egress_warning_mb'] } : {}),
      ...(isNum(p['egress_conserve_mb']) ? { egress_conserve_mb: p['egress_conserve_mb'] } : {}),
      egress_conserve_default: p['egress_conserve_default'] === true,
      template_path: isStr(p['template_path']) ? p['template_path'] : '',
      ...(isStr(p['template_url']) ? { template_url: p['template_url'] } : {}),
      ...(isStr(p['source_template_path']) ? { source_template_path: p['source_template_path'] } : {}),
      ...(isStr(p['ui_definition_path']) ? { ui_definition_path: p['ui_definition_path'] } : {}),
      ...(isStr(p['launch_url_template']) ? {
        launch_url_template: p['launch_url_template'],
        default_launch_url: isStr(p['default_launch_url']) ? p['default_launch_url'] : p['launch_url_template'],
      } : {}),
      ...(isStr(p['script_path']) ? { script_path: p['script_path'] } : {}),
      ...(isStr(p['script_url']) ? { script_url: p['script_url'] } : {}),
      ...(isStr(p['script_command_template']) ? { script_command_template: p['script_command_template'] } : {}),
      ...(isStr(p['script_command']) ? { script_command: p['script_command'] } : {}),
      default_region: p['default_region'],
      regions,
      compute: {
        default_sku: comp['default_sku'],
        allowed_skus: allowedSkus,
        ram_mib: isNum(comp['ram_mib']) ? comp['ram_mib'] : 1024,
        disk_type: isStr(comp['disk_type']) ? comp['disk_type'] : '',
        ...(isStr(comp['disk_tier']) ? { disk_tier: comp['disk_tier'] } : {}),
        disk_size_gb: isNum(comp['disk_size_gb']) ? comp['disk_size_gb'] : 30,
        disk_class: isStr(comp['disk_class']) ? comp['disk_class'] : 'ssd',
      },
      postgres_modes: pgModes,
      budget_alert: { amount_usd: isNum(ba['amount_usd']) ? ba['amount_usd'] : 1, thresholds },
      eligibility_summary: isStr(p['eligibility_summary']) ? p['eligibility_summary'] : '',
      teardown_hint: isStr(p['teardown_hint']) ? p['teardown_hint'] : '',
      parameters: params,
    };
  }
  const modes = Array.isArray(raw['connect_modes'])
    ? raw['connect_modes'].filter((m): m is CloudConnectModeSpec =>
        isObj(m) && (m['id'] === 'tailscale' || m['id'] === 'pairing') && isStr(m['label']) && typeof m['default'] === 'boolean' && Array.isArray(m['open_inbound_ports']))
    : [];
  const manifest: CloudManifest = {
    schema_version: 1,
    release_tag: isStr(raw['release_tag']) ? raw['release_tag'] : DEFAULT_CLOUD_MANIFEST.release_tag,
    eligibility_disclaimer: isStr(raw['eligibility_disclaimer']) ? raw['eligibility_disclaimer'] : DEFAULT_CLOUD_MANIFEST.eligibility_disclaimer,
    connect_modes: modes.length > 0 ? modes : DEFAULT_CLOUD_MANIFEST.connect_modes,
    providers: out,
  };
  for (const id of CLOUD_PROVIDER_ORDER) {
    buildCloudDeployCommand(manifest, id);
    if (manifest.providers[id].launch_url_template) buildCloudLaunchUrl(manifest, id);
  }
  return manifest;
}

/** Resolves a provider's validated default/selected non-secret launch options. */
export function normalizeLaunchSelection(
  provider: CloudProviderSpec,
  sel?: CloudLaunchSelection,
): Required<Omit<CloudLaunchSelection, 'extraParams'>> {
  const defaultPg = (provider.postgres_modes.find((m) => m.default) ?? provider.postgres_modes[0])?.id ?? 'local';
  const region = sel?.region && provider.regions.includes(sel.region) ? sel.region : provider.default_region;
  const postgresMode = sel?.postgresMode && provider.postgres_modes.some((m) => m.id === sel.postgresMode)
    ? sel.postgresMode
    : defaultPg;
  const instanceType = sel?.instanceType && provider.compute.allowed_skus.includes(sel.instanceType)
    ? sel.instanceType
    : provider.compute.default_sku;
  const connectMode: CloudConnectModeId = sel?.connectMode === 'pairing' ? 'pairing' : 'tailscale';
  return { region, postgresMode, instanceType, connectMode };
}

const upsertQueryParam = (url: string, key: string, val: string): string => {
  const hashIdx = url.indexOf('#');
  const setIn = (qs: string): string => {
    const parts = qs ? qs.split('&').filter((p) => p.length > 0 && p.split('=')[0] !== encodeURIComponent(key)) : [];
    parts.push(`${encodeURIComponent(key)}=${encodeURIComponent(val)}`);
    return parts.join('&');
  };
  if (hashIdx >= 0) {
    const head = url.slice(0, hashIdx);
    const hash = url.slice(hashIdx);
    const hq = hash.indexOf('?');
    if (hq >= 0) return `${head}${hash.slice(0, hq + 1)}${setIn(hash.slice(hq + 1))}`;
  }
  const qIdx = (hashIdx >= 0 ? url.slice(0, hashIdx) : url).indexOf('?');
  const tail = hashIdx >= 0 ? url.slice(hashIdx) : '';
  const base = hashIdx >= 0 ? url.slice(0, hashIdx) : url;
  return qIdx >= 0 ? `${base.slice(0, qIdx + 1)}${setIn(base.slice(qIdx + 1))}${tail}` : `${base}?${setIn('')}${tail}`;
};

/**
 * Builds a strictly secret-free 1-click AWS/GCP/Azure deploy URL from `manifest`
 * (`specs/cloud.md` §6.1, `INV-CLOUD-13`). Secret or unmapped parameters are never interpolated.
 */
export function buildCloudLaunchUrl(
  manifest: CloudManifest,
  providerId: CloudProviderId,
  selection?: CloudLaunchSelection,
): string {
  const provider = manifest.providers[providerId];
  if (!provider) {
    throw Object.assign(new Error(`Unknown cloud provider '${providerId}'.`), { code: 'E_LAUNCH_URL_INVALID' });
  }
  if (!provider.launch_url_template) {
    throw Object.assign(new Error(`Provider '${providerId}' uses script-only deployment (no launch_url_template).`), { code: 'E_LAUNCH_URL_INVALID' });
  }
  const norm = normalizeLaunchSelection(provider, selection);
  let templateUrlEncoded = '';
  if (provider.launch_url_template.includes('{template_url_encoded}')) {
    const cleanTpl = sanitizeStrictHttpsUrl(provider.template_url);
    if (!cleanTpl) {
      throw Object.assign(new Error(`Provider '${providerId}' template_url must be strict https://.`), { code: 'E_LAUNCH_URL_INVALID' });
    }
    const tplParsed = new URL(cleanTpl);
    checkParamsSecretFree(tplParsed.searchParams);
    if (SECRET_VALUE_RE.test(cleanTpl)) {
      throw Object.assign(new Error(`Provider '${providerId}' template_url contains a forbidden secret pattern.`), { code: 'E_LAUNCH_URL_SECRET' });
    }
    templateUrlEncoded = encodeURIComponent(cleanTpl);
  }
  const values: Readonly<Record<string, string>> = {
    region: encodeURIComponent(norm.region),
    template_url_encoded: templateUrlEncoded,
    postgres_mode: encodeURIComponent(norm.postgresMode),
    instance_type: encodeURIComponent(norm.instanceType),
  };
  let url = provider.launch_url_template.replace(PLACEHOLDER_RE, (_m, name: string) => {
    if (!ALLOWED_PLACEHOLDERS.has(name)) {
      throw Object.assign(new Error(`Disallowed placeholder '{${name}}' in cloud launch URL template.`), { code: 'E_LAUNCH_URL_INVALID' });
    }
    return values[name] ?? '';
  });
  if (selection?.extraParams) {
    for (const [key, rawVal] of Object.entries(selection.extraParams)) {
      if (SECRET_KEY_RE.test(key)) continue;
      const spec = Object.prototype.hasOwnProperty.call(provider.parameters, key) ? provider.parameters[key] : undefined;
      if (!spec || spec.secret !== false || !spec.url_param || SECRET_KEY_RE.test(spec.url_param)) continue;
      const val = typeof rawVal === 'string' ? rawVal.trim() : '';
      if (!val || !SAFE_PARAM_VALUE_RE.test(val) || SECRET_VALUE_RE.test(val)) continue;
      if (spec.allowed && !spec.allowed.includes(val)) continue;
      url = upsertQueryParam(url, spec.url_param, val);
    }
  }
  return assertSecretFreeLaunchUrl(url, providerId);
}

/** Builds a validated, secret-free `launch.sh` deploy command (zero console/S3 URLs, zero secrets in argv). */
export function buildCloudDeployCommand(
  manifest: CloudManifest,
  providerId: CloudProviderId,
  selection?: CloudLaunchSelection,
): string {
  const provider = manifest.providers[providerId];
  if (!provider) {
    throw Object.assign(new Error(`Unknown cloud provider '${providerId}'.`), { code: 'E_LAUNCH_SCRIPT_INVALID' });
  }
  const norm = normalizeLaunchSelection(provider, selection);
  const values: Readonly<Record<string, string>> = {
    region: norm.region,
    postgres_mode: norm.postgresMode,
    instance_type: norm.instanceType,
    connect_mode: norm.connectMode,
  };
  for (const [k, v] of Object.entries(values)) {
    if (!SAFE_SCRIPT_ARG_RE.test(v) || SECRET_VALUE_RE.test(v)) {
      throw Object.assign(new Error(`Invalid cloud deploy script argument '${k}'.`), { code: 'E_LAUNCH_SCRIPT_INVALID' });
    }
  }
  const tpl = (provider.script_command_template ?? DEFAULT_SCRIPT_COMMAND_TEMPLATES[providerId]).trim();
  const cmd = tpl.replace(PLACEHOLDER_RE, (_m, name: string) => {
    if (!ALLOWED_SCRIPT_PLACEHOLDERS.has(name)) {
      throw Object.assign(new Error(`Disallowed placeholder '{${name}}' in cloud deploy script template.`), { code: 'E_LAUNCH_SCRIPT_INVALID' });
    }
    return values[name] ?? '';
  });
  if (SECRET_VALUE_RE.test(cmd)) {
    throw Object.assign(new Error('Cloud deploy script command contains a forbidden secret pattern.'), { code: 'E_LAUNCH_SCRIPT_SECRET' });
  }
  if (FORBIDDEN_CONSOLE_URL_RE.test(cmd) || cmd.includes('..')) {
    throw Object.assign(new Error('Cloud deploy script command contains a forbidden URL or path traversal.'), { code: 'E_LAUNCH_SCRIPT_INVALID' });
  }
  const pfx = ALLOWED_SCRIPT_PREFIX_RE.exec(cmd);
  if (!pfx || !SAFE_SCRIPT_TAIL_RE.test(cmd.slice(pfx[0].length))) {
    throw Object.assign(new Error(`Cloud deploy script command is not an allowlisted launch.sh invocation for '${providerId}'.`), { code: 'E_LAUNCH_SCRIPT_INVALID' });
  }
  return cmd;
}

/** Builds the crisp `@lead` chat prompt requesting a script-based cloud deploy with zero secrets in argv. */
export function buildCloudDeployPrompt(
  manifest: CloudManifest,
  providerId: CloudProviderId,
  selection?: CloudLaunchSelection,
): string {
  const provider = manifest.providers[providerId];
  if (!provider) {
    throw Object.assign(new Error(`Unknown cloud provider '${providerId}'.`), { code: 'E_LAUNCH_SCRIPT_INVALID' });
  }
  const norm = normalizeLaunchSelection(provider, selection);
  const cmd = buildCloudDeployCommand(manifest, providerId, norm);
  const access = norm.connectMode === 'tailscale' ? 'Tailscale (0 public ports)' : 'one-time pairing link (ports 80/443 Auto-TLS)';
  return `@lead Deploy Impromptu on ${provider.name} via script (region: ${norm.region}, PostgreSQL: ${norm.postgresMode}, access mode: ${access}). Start with --dry-run, then run:\n\`\`\`bash\n${cmd}\n\`\`\`\nRead any secrets strictly from a 0600 file, environment variable, or silent prompt (never pass secrets in argv).`;
}

/** Creates the default HTTP / Direct-Store API adapter for the 4-step Cloud Setup Drawer. */
export function createHttpCloudLauncherApi(client: ImpClient = getDefaultImpClient()): CloudLauncherApi {
  const send = <T>(path: string, method: string, body?: unknown, signal?: AbortSignal): Promise<T> =>
    client.json<T>(path, {
      method,
      cache: 'no-store',
      ...(body !== undefined ? { headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) } : {}),
      ...(signal ? { signal } : {}),
    });
  return {
    async getCatalog(signal) {
      const ctx = await resolveCloudDirectStore(client, signal);
      const raw = ctx
        ? unwrapEnvelope((await ctx.ds.dispatchAgentCommand(client, ctx.b, { op: 'cloud.launch_catalog', door: 'read', params: {}, targetActor: CLOUD_COMMAND_TARGET, ...(signal ? { signal } : {}) })).result, 'catalog')
        : await send<unknown>('/api/cloud/catalog', 'GET', undefined, signal);
      return parseCloudManifest(raw);
    },
    async probeTarget(targetUrl, signal) {
      const ctx = await resolveCloudDirectStore(client, signal);
      if (ctx) {
        const out = await ctx.ds.dispatchAgentCommand<unknown>(client, ctx.b, {
          op: 'cloud.target_probe',
          door: 'read',
          params: { target_url: targetUrl },
          targetActor: CLOUD_COMMAND_TARGET,
          ...(signal ? { signal } : {}),
        });
        return unwrapEnvelope<CloudTargetProbeReport>(out.result, 'probe');
      }
      return send<CloudTargetProbeReport>('/api/cloud/targets/probe', 'POST', { target_url: targetUrl }, signal);
    },
    async connectTarget(req, signal) {
      const ctx = await resolveCloudDirectStore(client, signal);
      if (ctx) {
        if (req.pairing_token || req.bearer_token) {
          throw Object.assign(
            new Error('Open the pairing link directly on your cloud instance in Direct-Store mode; plaintext tokens are never written to Store.'),
            { status: 400, code: 'E_DIRECT_STORE_SECRET_BLOCKED' },
          );
        }
        const out = await ctx.ds.dispatchAgentCommand<PinnedCloudTarget>(client, ctx.b, {
          op: 'cloud.target_connect',
          door: 'two_way',
          params: {
            target_url: req.target_url,
            ...(req.expected_instance_id ? { expected_instance_id: req.expected_instance_id } : {}),
            ...(req.expected_store_uid ? { expected_store_uid: req.expected_store_uid } : {}),
            ...(req.label ? { label: req.label } : {}),
          },
          targetActor: CLOUD_COMMAND_TARGET,
          ...(signal ? { signal } : {}),
        });
        return out.result;
      }
      return send<PinnedCloudTarget>('/api/cloud/targets/connect', 'POST', req, signal);
    },
    async askLeadToDeploy(prompt, signal) {
      const clientOpId = globalThis.crypto?.randomUUID?.() ?? `cloud-deploy-${Date.now()}`;
      const ctx = await resolveCloudDirectStore(client, signal);
      if (ctx) {
        const res = await ctx.ds.commitReplyDirect(client, ctx.b, {
          clientOpId,
          target: { kind: 'omni' },
          body: prompt,
          mentions: ['lead'],
          attachments: [],
          channel: 'main',
          sourceView: 'settings',
        }, signal);
        if (!res.ok) {
          throw Object.assign(new Error(res.message || 'Could not send deploy prompt to @lead.'), {
            status: res.status,
            ...(res.code ? { code: res.code } : {}),
          });
        }
        return { messageId: res.messageId };
      }
      return send<{ readonly messageId?: string }>('/api/reply', 'POST', {
        body: prompt,
        to: ['lead'],
        client_op_id: clientOpId,
        channel: 'main',
        source_view: 'settings',
      }, signal);
    },
  };
}

const mkEl = <K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  cls?: string,
  text?: string,
): HTMLElementTagNameMap[K] => {
  const el = doc.createElement(tag);
  if (cls) el.className = cls;
  if (text !== undefined) el.textContent = text;
  return el;
};

const mkBadge = (doc: Document, text: string, tone: BadgeTone, part?: string): ImpBadge => {
  const b = doc.createElement('imp-badge') as ImpBadge;
  b.size = 'sm';
  b.variant = 'soft';
  b.tone = tone;
  b.textContent = text;
  if (part) b.dataset['part'] = part;
  return b;
};

const mkBtn = (
  doc: Document,
  text: string,
  variant: ButtonVariant,
  action: string,
  onClick: () => void,
  signal?: AbortSignal,
  disabled = false,
): ImpButton => {
  const b = doc.createElement('imp-button') as ImpButton;
  b.size = 'sm';
  b.variant = variant;
  b.disabled = disabled;
  b.setAttribute('aria-disabled', String(disabled));
  b.dataset['action'] = action;
  b.textContent = text;
  b.addEventListener('imp-action', () => {
    if (!b.disabled) onClick();
  }, signal ? { signal } : undefined);
  return b;
};

const scrubToken = (msg: string, token?: string): string => {
  let out = msg;
  if (token && token.length >= 2) out = out.split(token).join('[REDACTED]');
  return out.replace(/([?&]pair=)[^&\s#]+/gi, '$1[REDACTED]');
};

const CMD_NODE_ID_RE = /['"`]?\bcmd:[0-9a-zA-Z._:-]+['"`]?/g;

/** Scrubs pairing tokens and raw Direct-Store `cmd:<id>` node IDs from user-facing error text. */
const sanitizeCloudErrorText = (raw: string, fallback: string, secret?: string): string => {
  const cleaned = scrubToken(raw, secret).trim();
  if (!cleaned) return fallback;
  const withoutCmd = cleaned.replace(CMD_NODE_ID_RE, '').replace(/\s{2,}/g, ' ').trim();
  return withoutCmd || fallback;
};

const errStatus = (e: unknown): number => {
  const s = (e as { status?: unknown } | null)?.status;
  return typeof s === 'number' ? s : 0;
};

const errMessage = (e: unknown, fallback: string, secret?: string): string => {
  if ((e as { code?: unknown } | null)?.code === 'E_COMMAND_TIMEOUT') {
    return `${fallback.replace(/\.$/, '')} (timed out waiting for the host agent).`;
  }
  return sanitizeCloudErrorText(e instanceof Error ? e.message : '', fallback, secret);
};

const mkCallout = (doc: Document, tone: CalloutTone, text: string, part: string, title?: string): ImpCallout => {
  const c = doc.createElement('imp-callout') as ImpCallout;
  c.tone = tone;
  if (title) c.title = title;
  c.dataset['part'] = part;
  const safeText = tone === 'danger' || tone === 'warning'
    ? sanitizeCloudErrorText(text, 'Cloud request failed. Please try again.')
    : text;
  c.append(mkEl(doc, 'span', undefined, safeText));
  return c;
};

const mkExtLink = (doc: Document, href: string, label: string, cls: string, part?: string): HTMLAnchorElement => {
  const a = mkEl(doc, 'a', cls, label);
  a.href = href;
  a.target = '_blank';
  a.rel = 'noopener noreferrer';
  if (part) a.dataset['part'] = part;
  return a;
};

/** Renders the calm two-action Welcome header card (`Try Demo` + `Set up on Cloud (Free Tier)`). */
export function mountCloudWelcomeCard(host: HTMLElement, opts: CloudWelcomeCardOptions): HTMLElement {
  const doc = host.ownerDocument;
  defineButton();
  ensureCloudStyles(doc);
  const card = mkEl(doc, 'section', 'imp-wb-cloud-welcome');
  card.dataset['part'] = 'cloud-welcome-card';
  card.setAttribute('aria-label', 'Get started with Impromptu');
  const textCol = mkEl(doc, 'div', 'imp-wb-cloud-field');
  textCol.append(
    mkEl(doc, 'h2', 'imp-wb-cloud-title', opts.title ?? 'Welcome to Impromptu'),
    mkEl(doc, 'p', 'imp-wb-cloud-copy', opts.subtitle ?? 'Try an isolated local demo immediately, or launch your own free-tier cloud instance with zero SSH.'),
  );
  const actions = mkEl(doc, 'div', 'imp-wb-cloud-actions');
  actions.append(
    mkBtn(doc, 'Try Demo', 'secondary', 'try-demo', () => { void opts.onTryDemo(); }, opts.signal),
    mkBtn(doc, 'Set up on Cloud (Free Tier)', 'primary', 'open-cloud-launcher', () => { void opts.onOpenCloudLauncher(); }, opts.signal),
  );
  card.append(textCol, actions);
  host.append(card);
  return card;
}

/** Renders the quiet non-blocking demo topbar pill (`Demo · Set up on Cloud (Free Tier) →`). */
export function mountDemoCloudPill(host: HTMLElement, opts: DemoCloudPillOptions): HTMLElement {
  const doc = host.ownerDocument;
  defineButton();
  ensureCloudStyles(doc);
  const wrap = mkEl(doc, 'div', 'imp-wb-cloud-pill');
  wrap.dataset['part'] = 'demo-cloud-pill';
  const openBtn = mkBtn(doc, '', 'outline', 'open-cloud-launcher', () => { void opts.onOpenCloudLauncher(); }, opts.signal);
  openBtn.setAttribute('aria-label', 'Demo \u00b7 Set up on Cloud (Free Tier)');
  const openText = mkEl(doc, 'span', 'imp-wb-cloud-pill-text');
  openText.append(
    mkEl(doc, 'span', undefined, 'Demo'),
    mkEl(doc, 'span', 'imp-wb-cloud-pill-full', ' \u00b7 Set up on Cloud (Free Tier)'),
  );
  const openArrow = mkEl(doc, 'span', 'imp-wb-cloud-pill-arrow', '\u2192');
  openArrow.setAttribute('aria-hidden', 'true');
  openBtn.append(openText, openArrow);
  wrap.append(openBtn);
  if (opts.onResetDemo) {
    const resetBtn = mkBtn(doc, '', 'ghost', 'reset-demo', () => { void opts.onResetDemo?.(); }, opts.signal);
    resetBtn.setAttribute('aria-label', 'Reset Demo');
    const resetText = mkEl(doc, 'span', 'imp-wb-cloud-pill-text');
    resetText.append(
      mkEl(doc, 'span', undefined, 'Reset'),
      mkEl(doc, 'span', 'imp-wb-cloud-pill-full', ' Demo'),
    );
    resetBtn.append(resetText);
    wrap.append(resetBtn);
  }
  host.append(wrap);
  return wrap;
}

export interface CloudWelcomeChromeOptions {
  readonly topbarHost: HTMLElement;
  readonly viewsHost: HTMLElement;
  readonly demoMode?: boolean;
  readonly showWelcome?: boolean;
  readonly onOpenCloudLauncher: () => void | Promise<void>;
  readonly onTryDemo?: () => void | Promise<void>;
  readonly onResetDemo?: () => void | Promise<void>;
  readonly signal?: AbortSignal;
}

/** Mounts the Welcome choice header and/or demo topbar pill using the shared styled helpers. */
export function mountCloudWelcomeChrome(opts: CloudWelcomeChromeOptions): void {
  if (opts.signal?.aborted) return;
  const pinDemo = (): void => {
    if (opts.topbarHost.querySelector('[data-part="demo-cloud-pill"]')) return;
    const rightSlot = opts.topbarHost.querySelector('.imp-wb-topbar-right') as HTMLElement | null;
    const slot = rightSlot ?? opts.topbarHost;
    const pill = mountDemoCloudPill(slot, {
      onOpenCloudLauncher: opts.onOpenCloudLauncher,
      ...(opts.onResetDemo ? { onResetDemo: opts.onResetDemo } : {}),
      ...(opts.signal ? { signal: opts.signal } : {}),
    });
    if (rightSlot) rightSlot.prepend(pill);
  };
  if (opts.demoMode) pinDemo();
  if (opts.showWelcome && !opts.viewsHost.querySelector('[data-part="cloud-welcome-card"]')) {
    const card = mountCloudWelcomeCard(opts.viewsHost, {
      onTryDemo: () => { card.hidden = true; pinDemo(); return opts.onTryDemo?.(); },
      onOpenCloudLauncher: opts.onOpenCloudLauncher,
      ...(opts.signal ? { signal: opts.signal } : {}),
    });
    opts.viewsHost.prepend(card);
  }
}

const formatProviderSummary = (prov: CloudProviderSpec): string => {
  const c = prov.compute;
  const ram = c.ram_mib >= 1024 ? `${formatNumber(c.ram_mib / 1024)} GiB` : `${formatNumber(c.ram_mib)} MiB`;
  return `${c.default_sku} \u00b7 ${ram} RAM \u00b7 ${c.disk_size_gb} GB ${c.disk_type}`;
};

/**
 * Renders the reusable two-stage three-cloud free-tier picker (Choose Cloud -> Configure) strictly
 * from `manifest` using `<imp-select>`, `<imp-button>`, and `<imp-badge>` (zero raw native select or dialog elements).
 */
export function renderCloudProviderCards(doc: Document, opts: CloudProviderCardsOptions): HTMLElement {
  defineBadge();
  defineButton();
  defineSelect();
  ensureCloudStyles(doc);
  const { manifest, signal } = opts;
  const tsMode = manifest.connect_modes.find((m) => m.id === 'tailscale');
  const tsAuthKeyUrl = sanitizeStrictHttpsUrl(tsMode?.auth_key_url);
  const localSels: Partial<Record<CloudProviderId, Required<Omit<CloudLaunchSelection, 'extraParams'>>>> = {};
  let active: CloudProviderId | null = opts.selectedProvider ?? null;
  const root = mkEl(doc, 'div', 'imp-wb-cloud-grid');
  root.dataset['part'] = 'cloud-provider-cards';

  const buildConfigCard = (id: CloudProviderId): HTMLElement => {
    const prov = manifest.providers[id];
    let sel = normalizeLaunchSelection(prov, localSels[id] ?? opts.selections?.[id]);
    const card = mkEl(doc, 'article', 'imp-wb-cloud-card');
    card.dataset['part'] = 'cloud-provider-card';
    card.dataset['provider'] = id;

    const head = mkEl(doc, 'div', 'imp-wb-cloud-sb');
    head.append(
      mkEl(doc, 'h4', 'imp-wb-cloud-title', prov.name),
      mkBadge(doc, prov.badge, id === 'gcp' ? 'ok' : 'info', 'cloud-tier-badge'),
    );

    const pgField = mkEl(doc, 'div', 'imp-wb-cloud-field');
    const pgLabel = mkEl(doc, 'span', 'imp-wb-cloud-label', 'PostgreSQL');
    const pgSel = doc.createElement('imp-select') as ImpSelect;
    pgSel.size = 'sm';
    pgSel.dataset['part'] = 'cloud-postgres-select';
    pgSel.dataset['provider'] = id;
    pgSel.setAttribute('aria-label', `${prov.name} PostgreSQL mode`);
    pgSel.options = prov.postgres_modes.map((m) => ({ value: m.id, label: m.label }));
    pgSel.value = sel.postgresMode;
    pgField.append(pgLabel, pgSel);

    const connField = mkEl(doc, 'div', 'imp-wb-cloud-field');
    connField.append(mkEl(doc, 'span', 'imp-wb-cloud-label', 'Connection'));
    const seg = mkEl(doc, 'div', 'imp-wb-cloud-seg');
    seg.setAttribute('role', 'group');
    seg.setAttribute('aria-label', `${prov.name} connection mode`);
    const tsBtn = mkEl(doc, 'button', 'imp-wb-cloud-seg-btn', 'Tailscale \u00b7 0 public ports');
    tsBtn.type = 'button';
    tsBtn.dataset['action'] = 'select-connect-mode';
    tsBtn.dataset['mode'] = 'tailscale';
    const pairBtn = mkEl(doc, 'button', 'imp-wb-cloud-seg-btn', 'One-time pairing link');
    pairBtn.type = 'button';
    pairBtn.dataset['action'] = 'select-connect-mode';
    pairBtn.dataset['mode'] = 'pairing';
    seg.append(tsBtn, pairBtn);

    const tsHint = mkEl(doc, 'div', 'imp-wb-cloud-field');
    tsHint.dataset['part'] = 'tailscale-hint';
    if (tsAuthKeyUrl) {
      tsHint.append(mkExtLink(doc, tsAuthKeyUrl, 'Generate Tailscale auth key ->', 'imp-wb-cloud-link', 'tailscale-auth-key-link'));
    }
    tsHint.append(mkEl(doc, 'p', 'imp-wb-cloud-copy', 'Recommended. Copy your single-use key and supply it via the script\u2019s silent prompt, env var, or a 0600 file (never passed in command arguments).'));
    const pairHint = mkEl(doc, 'p', 'imp-wb-cloud-copy', 'No extra account. Opens ports 80/443 for Auto-TLS and prints a 15-minute single-use pairing link in script output.');
    pairHint.dataset['part'] = 'pairing-hint';
    connField.append(seg, tsHint, pairHint);

    const regField = mkEl(doc, 'div', 'imp-wb-cloud-field');
    regField.append(mkEl(doc, 'span', 'imp-wb-cloud-label', 'Free-tier region'));
    const regSel = doc.createElement('imp-select') as ImpSelect;
    regSel.size = 'sm';
    regSel.dataset['part'] = 'cloud-region-select';
    regSel.dataset['provider'] = id;
    regSel.setAttribute('aria-label', `${prov.name} region`);
    regSel.options = prov.regions.map((r) => ({ value: r, label: r }));
    regSel.value = sel.region;
    regField.append(regSel);

    const details = mkEl(doc, 'details', 'imp-wb-cloud-details');
    details.dataset['part'] = 'cloud-eligibility';
    const budgetAmt = Number.isInteger(prov.budget_alert.amount_usd) ? String(prov.budget_alert.amount_usd) : prov.budget_alert.amount_usd.toFixed(2);
    const thresh = prov.budget_alert.thresholds.map((t) => `${t.percent}%`).join(' / ');
    details.append(
      mkEl(doc, 'summary', undefined, `Eligibility & $${budgetAmt}/mo budget alert`),
      mkEl(doc, 'p', 'imp-wb-cloud-copy', prov.eligibility_summary),
      mkEl(doc, 'p', 'imp-wb-cloud-copy', `Optional $${budgetAmt}/mo budget alert${thresh ? ` (${thresh})` : ''}. Teardown: ${prov.teardown_hint}`),
    );

    let currentCmd = buildCloudDeployCommand(manifest, id, sel);
    const scriptField = mkEl(doc, 'div', 'imp-wb-cloud-field');
    scriptField.append(mkEl(doc, 'span', 'imp-wb-cloud-label', 'Deploy script'));
    const cmdPre = mkEl(doc, 'pre', 'imp-wb-cloud-cmd');
    cmdPre.dataset['part'] = 'cloud-deploy-command';
    cmdPre.dataset['provider'] = id;
    const cmdCode = mkEl(doc, 'code', undefined, currentCmd);
    cmdPre.append(cmdCode);
    scriptField.append(cmdPre);

    const statusEl = mkEl(doc, 'p', 'imp-wb-cloud-copy');
    statusEl.dataset['part'] = 'cloud-deploy-status';
    statusEl.setAttribute('role', 'status');
    statusEl.setAttribute('aria-live', 'polite');
    statusEl.hidden = true;
    const setStatus = (msg: string, state: 'ok' | 'info' | 'error'): void => {
      statusEl.textContent = state === 'error' ? sanitizeCloudErrorText(msg, 'Could not send deploy prompt to @lead.') : msg;
      statusEl.dataset['state'] = state;
      statusEl.hidden = !msg;
    };

    const deployBtn = mkEl(doc, 'button', 'imp-wb-cloud-cta', 'Deploy via script with @lead');
    deployBtn.type = 'button';
    deployBtn.dataset['part'] = 'cloud-deploy-lead';
    deployBtn.dataset['action'] = 'deploy-with-lead';
    deployBtn.dataset['provider'] = id;

    let copyTimer: ReturnType<typeof setTimeout> | null = null;
    const clearCopyTimer = (): void => { if (copyTimer !== null) { clearTimeout(copyTimer); copyTimer = null; } };
    signal?.addEventListener('abort', clearCopyTimer, { once: true });
    const copyBtn = mkBtn(doc, 'Copy deploy script', 'secondary', 'copy-deploy-script', () => {
      const write = opts.copyText
        ?? (doc.defaultView?.navigator?.clipboard?.writeText
          ? (t: string) => doc.defaultView!.navigator.clipboard.writeText(t)
          : null);
      if (!write) {
        setStatus('Clipboard unavailable \u2014 select and copy the command above.', 'info');
        return;
      }
      void Promise.resolve().then(() => write(currentCmd)).then(() => {
        if (signal?.aborted) return;
        clearCopyTimer();
        copyBtn.textContent = 'Copied!';
        setStatus('Deploy script copied to clipboard.', 'ok');
        copyTimer = setTimeout(() => {
          copyTimer = null;
          if (!signal?.aborted) copyBtn.textContent = 'Copy deploy script';
        }, 2000);
      }).catch(() => {
        if (!signal?.aborted) setStatus('Clipboard unavailable \u2014 select and copy the command above.', 'info');
      });
    }, signal);
    copyBtn.dataset['part'] = 'cloud-copy-script';
    copyBtn.dataset['provider'] = id;

    const deployActions = mkEl(doc, 'div', 'imp-wb-cloud-actions');
    deployActions.append(deployBtn, copyBtn);

    const applySel = (patch: Partial<CloudLaunchSelection>, notify: boolean): void => {
      sel = normalizeLaunchSelection(prov, { ...sel, ...patch });
      localSels[id] = sel;
      tsBtn.setAttribute('aria-pressed', String(sel.connectMode === 'tailscale'));
      pairBtn.setAttribute('aria-pressed', String(sel.connectMode === 'pairing'));
      tsHint.hidden = sel.connectMode !== 'tailscale';
      pairHint.hidden = sel.connectMode !== 'pairing';
      currentCmd = buildCloudDeployCommand(manifest, id, sel);
      cmdCode.textContent = currentCmd;
      if (notify) opts.onSelectionChange?.(id, sel);
    };
    applySel({}, false);

    pgSel.addEventListener('imp-change', () => applySel({ postgresMode: pgSel.value }, true), signal ? { signal } : undefined);
    regSel.addEventListener('imp-change', () => applySel({ region: regSel.value }, true), signal ? { signal } : undefined);
    tsBtn.addEventListener('click', () => applySel({ connectMode: 'tailscale' }, true), signal ? { signal } : undefined);
    pairBtn.addEventListener('click', () => applySel({ connectMode: 'pairing' }, true), signal ? { signal } : undefined);
    deployBtn.addEventListener('click', () => {
      if (deployBtn.disabled) return;
      opts.onLaunch?.(id, currentCmd);
      if (!opts.onDeployWithLead) {
        setStatus(
          opts.demoMode
            ? 'Demo mode has no live @lead \u2014 copy the deploy script above to run locally.'
            : 'Copy the deploy script above to run locally in your terminal.',
          'info',
        );
        return;
      }
      const prompt = buildCloudDeployPrompt(manifest, id, sel);
      deployBtn.disabled = true;
      deployBtn.setAttribute('aria-disabled', 'true');
      deployBtn.textContent = 'Sending to @lead\u2026';
      void Promise.resolve().then(() => opts.onDeployWithLead!(id, prompt, currentCmd)).then(() => {
        if (signal?.aborted) return;
        setStatus('Sent deploy prompt to @lead in Chat.', 'ok');
      }).catch((err: unknown) => {
        if (signal?.aborted) return;
        setStatus(errMessage(err, 'Could not send deploy prompt to @lead.'), 'error');
      }).finally(() => {
        if (signal?.aborted) return;
        deployBtn.disabled = false;
        deployBtn.setAttribute('aria-disabled', 'false');
        deployBtn.textContent = 'Deploy via script with @lead';
      });
    }, signal ? { signal } : undefined);

    card.append(head, pgField, connField, regField, scriptField, details, deployActions, statusEl);
    return card;
  };

  const renderStage = (focusTarget?: CloudProviderId | 'back'): void => {
    root.replaceChildren();
    if (active === null) {
      root.className = 'imp-wb-cloud-grid';
      root.dataset['stage'] = 'choose';
      let toFocus: HTMLElement | null = null;
      for (const id of CLOUD_PROVIDER_ORDER) {
        const prov = manifest.providers[id];
        const btn = mkEl(doc, 'button', 'imp-wb-cloud-card imp-wb-cloud-pick');
        btn.type = 'button';
        btn.dataset['part'] = 'cloud-provider-option';
        btn.dataset['action'] = 'select-cloud-provider';
        btn.dataset['provider'] = id;
        const head = mkEl(doc, 'span', 'imp-wb-cloud-sb');
        head.append(
          mkEl(doc, 'span', 'imp-wb-cloud-title', prov.name),
          mkBadge(doc, prov.badge, id === 'gcp' ? 'ok' : 'info', 'cloud-tier-badge'),
        );
        const meta = mkEl(doc, 'span', 'imp-wb-cloud-sb');
        meta.append(
          mkEl(doc, 'span', 'imp-wb-cloud-copy', formatProviderSummary(prov)),
          mkEl(doc, 'span', 'imp-wb-cloud-pick-cta', 'Configure \u2192'),
        );
        btn.append(head, meta);
        btn.addEventListener('click', () => {
          active = id;
          opts.onSelectProvider?.(id);
          renderStage('back');
        }, signal ? { signal } : undefined);
        if (focusTarget === id) toFocus = btn;
        root.append(btn);
      }
      toFocus?.focus?.();
      return;
    }
    const chosen = active;
    root.className = 'imp-wb-cloud-col';
    root.dataset['stage'] = 'configure';
    const backRow = mkEl(doc, 'div', 'imp-wb-cloud-row');
    const backBtn = mkBtn(doc, '\u2190 Change cloud', 'ghost', 'change-cloud-provider', () => {
      active = null;
      opts.onSelectProvider?.(null);
      renderStage(chosen);
    }, signal);
    backRow.append(backBtn);
    root.append(backRow, buildConfigCard(chosen));
    if (focusTarget === 'back') backBtn.focus?.();
  };

  renderStage();
  return root;
}

/** Mounts the lazy 4-step Cloud Setup `<imp-drawer>` (`specs/cloud.md` §6.1). */
export function mountCloudLauncherDrawer(host: HTMLElement, opts: CloudLauncherOptions = {}): MountedCloudLauncher {
  const doc = host.ownerDocument;
  defineBadge();
  defineButton();
  defineCallout();
  defineCheckbox();
  defineInput();
  defineProgress();
  defineSelect();
  if (typeof customElements !== 'undefined' && !customElements.get('imp-drawer')) {
    customElements.define('imp-drawer', ImpDrawer);
  }
  ensureCloudStyles(doc);

  const ac = new AbortController();
  const sig = ac.signal;
  if (opts.signal) {
    if (opts.signal.aborted) ac.abort();
    else opts.signal.addEventListener('abort', () => dispose(), { once: true, signal: sig });
  }

  const demoMode = opts.demoMode === true;
  const api = opts.api ?? (demoMode ? null : createHttpCloudLauncherApi(opts.client ?? getDefaultImpClient()));
  const pollIntervalMs = Math.max(25, opts.pollIntervalMs ?? 2000);
  const maxPollAttempts = Math.max(1, opts.maxPollAttempts ?? 90);

  let manifest: CloudManifest = opts.manifest ? parseCloudManifest(opts.manifest) : DEFAULT_CLOUD_MANIFEST;
  let catalogLoaded = Boolean(opts.manifest) || demoMode;
  let step: CloudLauncherStep = opts.initialStep ?? 1;
  let selectedProvider: CloudProviderId | null = null;
  const selections: Record<CloudProviderId, Required<Omit<CloudLaunchSelection, 'extraParams'>>> = {
    aws: normalizeLaunchSelection(manifest.providers.aws),
    gcp: normalizeLaunchSelection(manifest.providers.gcp),
    azure: normalizeLaunchSelection(manifest.providers.azure),
  };

  let targetDraft = opts.initialTargetUrl ?? '';
  let lastDisplayUrl = '';
  let pendingHandoffUrl = '';
  let connectPhase: 'idle' | 'probing' | 'ready' | 'cors_fallback' | 'error' = 'idle';
  let connectMsg = '';
  let connectStartedAt = 0;
  let connectAttempts = 0;
  let pollTimer: ReturnType<typeof setTimeout> | null = null;
  let probeAc: AbortController | null = null;
  let connectedTarget: PinnedCloudTarget | null = null;
  let providerStatuses: readonly CloudProviderTileStatus[] = opts.providerStatuses ?? [];
  let providersLoaded = Boolean(opts.providerStatuses) || demoMode;
  let transferSecrets = false;
  let migrationSnap: CloudLauncherMigrationSnapshot | null = null;
  let migrationBusy = false;
  let inlineProvHost: HTMLElement | null = null;
  let inlineProvFilter = '';

  const drawer = doc.createElement('imp-drawer') as ImpDrawer;
  drawer.className = 'imp-wb-cloud-drawer';
  drawer.dataset['part'] = 'cloud-launcher-drawer';
  drawer.side = 'end';
  drawer.size = 'lg';
  drawer.modal = false;
  drawer.dismissible = true;
  drawer.title = 'Set up on Cloud (Free Tier)';

  const wrap = mkEl(doc, 'div', 'imp-wb-cloud-wrap');
  const stepper = mkEl(doc, 'ol', 'imp-wb-cloud-steps');
  stepper.dataset['part'] = 'cloud-launcher-stepper';
  stepper.setAttribute('aria-label', 'Cloud setup steps');
  const stepBtns = CLOUD_LAUNCHER_STEPS.map((s) => {
    const li = mkEl(doc, 'li');
    const b = mkEl(doc, 'button', 'imp-wb-cloud-step-btn', `${s.step}. ${s.label}`);
    b.type = 'button';
    b.dataset['step'] = String(s.step);
    b.addEventListener('click', () => {
      if (s.step === 1 && step === 1 && selectedProvider !== null) selectedProvider = null;
      setStep(s.step);
    }, { signal: sig });
    li.append(b);
    stepper.append(li);
    return b;
  });
  const body = mkEl(doc, 'div', 'imp-wb-cloud-col');
  body.dataset['part'] = 'cloud-launcher-body';
  const foot = mkEl(doc, 'div', 'imp-wb-cloud-sb');
  foot.dataset['part'] = 'cloud-launcher-footer';
  wrap.append(stepper, body, foot);
  drawer.append(wrap);
  host.append(drawer);

  // Keep the non-modal drawer flush below the workbench topbar so refresh and debug/feedback stay clickable.
  const findTopbar = (): HTMLElement | null =>
    (typeof doc.getElementById === 'function' ? doc.getElementById('pane-topbar') : null)
    ?? (typeof doc.querySelector === 'function' ? doc.querySelector<HTMLElement>('.imp-wb-topbar') : null);
  let observedTopbar: HTMLElement | null = null;
  const RoCtor = doc.defaultView?.ResizeObserver;
  const topbarRo = typeof RoCtor === 'function' ? new RoCtor(() => syncTopbarOffset()) : null;
  const syncTopbarOffset = (): void => {
    const tb = findTopbar();
    if (topbarRo && tb !== observedTopbar) {
      if (observedTopbar) topbarRo.unobserve(observedTopbar);
      observedTopbar = tb;
      if (tb) topbarRo.observe(tb);
    }
    const rect = tb && typeof tb.getBoundingClientRect === 'function' ? tb.getBoundingClientRect() : null;
    const bottom = rect && rect.height > 0 ? Math.max(0, Math.ceil(rect.bottom)) : 0;
    if (bottom > 0) {
      drawer.style?.setProperty?.('--_cloud-top', `${bottom}px`);
      drawer.dataset['belowTopbar'] = '1';
    } else {
      drawer.style?.removeProperty?.('--_cloud-top');
      delete drawer.dataset['belowTopbar'];
    }
  };
  doc.defaultView?.addEventListener?.('resize', syncTopbarOffset, { passive: true, signal: sig });

  const stopPolling = (): void => {
    if (pollTimer !== null) { clearTimeout(pollTimer); pollTimer = null; }
    probeAc?.abort();
    probeAc = null;
  };

  const openExternal = (url: string): void => {
    const clean = sanitizeStrictHttpsUrl(url);
    if (!clean) return;
    if (opts.onOpenExternal) { opts.onOpenExternal(clean); return; }
    doc.defaultView?.open?.(clean, '_blank', 'noopener,noreferrer');
  };

  const probeDemoTarget = async (targetUrl: string, pSig: AbortSignal): Promise<CloudTargetProbeReport> => {
    const fx = opts.fetchFn ?? globalThis.fetch;
    if (typeof fx !== 'function') throw new Error('Cross-origin fetch unavailable.');
    const r = await fx(`${targetUrl}/readyz`, { method: 'GET', credentials: 'omit', cache: 'no-store', signal: pSig });
    const h = await fx(`${targetUrl}/.well-known/impromptu`, { method: 'GET', credentials: 'omit', cache: 'no-store', signal: pSig });
    let instanceId: string | undefined;
    let storeUid: string | undefined;
    let version: string | undefined;
    if (h.ok) {
      try {
        const j: unknown = await h.json();
        if (isObj(j)) {
          if (isStr(j['instance_id'])) instanceId = j['instance_id'];
          if (isStr(j['store_uid'])) storeUid = j['store_uid'];
          if (isStr(j['version'])) version = j['version'];
        }
      } catch { /* ignore non-JSON hello */ }
    }
    return {
      target_url: targetUrl,
      ready: r.ok && h.ok,
      readyz_status: r.status,
      hello_status: h.status,
      store_ok: r.ok,
      ...(instanceId ? { instance_id: instanceId } : {}),
      ...(storeUid ? { store_uid: storeUid } : {}),
      ...(version ? { version } : {}),
    };
  };

  const runConnect = (rawInput: string): void => {
    stopPolling();
    const parsed = parseCloudTargetInput(rawInput, { allowPostgresDsn: false });
    if (!parsed.ok) {
      connectPhase = 'error';
      connectMsg = parsed.error;
      render();
      return;
    }
    const { targetUrl, displayUrl } = parsed.value;
    let pairingToken = parsed.value.pairingToken;
    lastDisplayUrl = displayUrl;
    pendingHandoffUrl = pairingToken ? `${targetUrl}/?pair=${encodeURIComponent(pairingToken)}` : targetUrl;
    // Never retain the pairing token in the visible draft once probing begins.
    targetDraft = displayUrl;
    connectPhase = 'probing';
    connectMsg = 'Waiting for TLS & PostgreSQL\u2026';
    connectStartedAt = Date.now();
    connectAttempts = 0;
    const myAc = (probeAc = new AbortController());
    render();

    const tick = async (): Promise<void> => {
      if (sig.aborted || myAc.signal.aborted) return;
      connectAttempts += 1;
      try {
        const rep = demoMode
          ? await probeDemoTarget(targetUrl, myAc.signal)
          : await (api ? api.probeTarget(targetUrl, myAc.signal) : Promise.reject(new Error('Cloud API unavailable.')));
        if (sig.aborted || myAc.signal.aborted) return;
        if (!rep.ready) {
          if (connectAttempts >= maxPollAttempts) {
            connectPhase = 'error';
            connectMsg = `Instance at ${displayUrl} is not ready yet (HTTP ${rep.readyz_status}). Retry once provisioning completes.`;
            render();
            return;
          }
          connectMsg = `Waiting for TLS & PostgreSQL\u2026 (${formatDuration(Math.max(0, Date.now() - connectStartedAt))})`;
          render();
          pollTimer = setTimeout(() => { pollTimer = null; void tick(); }, pollIntervalMs);
          return;
        }
        if (demoMode) {
          connectedTarget = {
            target_url: targetUrl,
            instance_id: rep.instance_id ?? 'remote',
            ...(rep.store_uid ? { store_uid: rep.store_uid } : {}),
            secret_key: '',
            connected_at_utc: new Date().toISOString(),
          };
          connectPhase = 'ready';
          connectMsg = 'Instance ready. Open your cloud origin to claim the owner session with same-origin cookies.';
          opts.onConnected?.(connectedTarget);
          render();
          return;
        }
        if (!api) throw new Error('Cloud API unavailable.');
        const tok = pairingToken;
        pendingHandoffUrl = targetUrl;
        const pinned = await api.connectTarget({
          target_url: targetUrl,
          ...(tok ? { pairing_token: tok } : {}),
          ...(rep.instance_id ? { expected_instance_id: rep.instance_id } : {}),
          ...(rep.store_uid ? { expected_store_uid: rep.store_uid } : {}),
        }, myAc.signal);
        pairingToken = undefined;
        if (sig.aborted || myAc.signal.aborted) return;
        connectedTarget = pinned;
        connectPhase = 'ready';
        connectMsg = `Instance ready and pinned (${pinned.instance_id}).`;
        opts.onConnected?.(pinned);
        render();
      } catch (err) {
        if (sig.aborted || myAc.signal.aborted) return;
        if (demoMode) {
          connectPhase = 'cors_fallback';
          connectMsg = 'Browser cross-origin check could not reach your instance (common on private tailnets). Open it directly in a new tab to complete pairing.';
          render();
          return;
        }
        connectPhase = 'error';
        connectMsg = errMessage(err, 'Could not connect to cloud instance.', pairingToken);
        pairingToken = undefined;
        render();
      }
    };
    void tick();
  };

  const loadCatalogIfNeeded = (): void => {
    if (catalogLoaded || !api?.getCatalog || sig.aborted) return;
    catalogLoaded = true;
    void api.getCatalog(sig).then((next) => {
      if (sig.aborted) return;
      manifest = next;
      for (const id of CLOUD_PROVIDER_ORDER) {
        selections[id] = normalizeLaunchSelection(manifest.providers[id], selections[id]);
      }
      if (step === 1) render();
    }).catch(() => { /* keep validated static manifest fallback */ });
  };

  const loadProvidersIfNeeded = (): void => {
    if (providersLoaded || !api?.listProviderStatuses || sig.aborted) return;
    providersLoaded = true;
    void api.listProviderStatuses(sig).then((list) => {
      if (sig.aborted) return;
      providerStatuses = list;
      if (step === 3) render();
    }).catch(() => { /* leave tiles clickable */ });
  };

  const renderStep1 = (): void => {
    const step1Title = (id: CloudProviderId | null): string =>
      id ? `Configure ${manifest.providers[id].name}` : 'Choose a free-tier cloud';
    const heading = mkEl(doc, 'h3', 'imp-wb-cloud-title', step1Title(selectedProvider));
    const deployWithLead = opts.onDeployWithLead
      ?? (!demoMode && api?.askLeadToDeploy
        ? async (_id: CloudProviderId, prompt: string) => { await api.askLeadToDeploy!(prompt, sig); }
        : undefined);
    body.append(
      heading,
      mkEl(doc, 'p', 'imp-wb-cloud-copy', manifest.eligibility_disclaimer),
      renderCloudProviderCards(doc, {
        manifest,
        selections,
        selectedProvider,
        demoMode,
        ...(deployWithLead ? { onDeployWithLead: deployWithLead } : {}),
        ...(opts.copyText ? { copyText: opts.copyText } : {}),
        onSelectProvider: (next) => {
          selectedProvider = next;
          heading.textContent = step1Title(next);
        },
        onSelectionChange: (id, next) => { selections[id] = next; },
        signal: sig,
      }),
    );
  };

  const hasDemoHandoff = (): boolean =>
    demoMode && (connectPhase === 'ready' || connectPhase === 'cors_fallback') && Boolean(pendingHandoffUrl);

  const renderStep2 = (): void => {
    body.append(
      mkEl(doc, 'h3', 'imp-wb-cloud-title', 'Connect your instance (zero SSH)'),
      mkEl(doc, 'p', 'imp-wb-cloud-copy', 'Paste your Tailscale URL (https://imp.<tailnet>.ts.net) or the one-time pairing link printed by launch.sh.'),
    );
    const field = mkEl(doc, 'div', 'imp-wb-cloud-field');
    const lbl = mkEl(doc, 'label', 'imp-wb-cloud-label', 'Instance URL or pairing link');
    lbl.setAttribute('for', 'imp-wb-cloud-drawer-target');
    const inp = doc.createElement('imp-input') as ImpInput;
    inp.id = 'imp-wb-cloud-drawer-target';
    inp.type = 'password';
    inp.size = 'sm';
    inp.placeholder = 'https://\u2026 or pairing link';
    inp.value = targetDraft;
    inp.dataset['part'] = 'cloud-target-input';
    inp.dataset['impSecret'] = '1';
    inp.setAttribute('autocomplete', 'off');
    inp.setAttribute('aria-label', 'Cloud instance URL or pairing link');
    inp.addEventListener('imp-input', () => { targetDraft = inp.value; }, { signal: sig });
    inp.addEventListener('keydown', (ev) => {
      if (ev.key === 'Enter' && !ev.isComposing && ev.keyCode !== 229) {
        ev.preventDefault();
        runConnect(inp.value);
      }
    }, { signal: sig });

    const connectVariant: ButtonVariant = connectPhase === 'ready' || hasDemoHandoff() ? 'secondary' : 'primary';
    const connectBtn = mkBtn(
      doc,
      connectPhase === 'probing' ? 'Checking\u2026' : 'Check & Connect',
      connectVariant,
      'connect-cloud-target',
      () => runConnect(inp.value),
      sig,
      connectPhase === 'probing',
    );
    const row = mkEl(doc, 'div', 'imp-wb-cloud-row');
    row.append(inp, connectBtn);
    if (connectPhase === 'probing') {
      row.append(mkBtn(doc, 'Cancel', 'ghost', 'cancel-cloud-probe', () => {
        stopPolling();
        connectPhase = 'idle';
        connectMsg = '';
        render();
      }, sig));
    }
    field.append(lbl, row);
    body.append(field);

    if (connectPhase !== 'idle' && connectMsg) {
      const tone: CalloutTone = connectPhase === 'ready' ? 'success' : connectPhase === 'error' ? 'danger' : connectPhase === 'cors_fallback' ? 'warning' : 'info';
      const co = mkCallout(doc, tone, connectMsg, 'cloud-connect-status');
      co.dataset['phase'] = connectPhase;
      body.append(co);
    }
    if (hasDemoHandoff()) {
      body.append(mkBtn(doc, 'Open Cloud Instance in New Tab ->', 'primary', 'handoff-cloud-instance', () => openExternal(pendingHandoffUrl), sig));
    }
  };

  const mountInlineProviders = async (providerId: string, container: HTMLElement): Promise<void> => {
    inlineProvFilter = providerId === 'more' ? '' : providerId;
    if (opts.onOpenProviders && !opts.providerSetupApi) {
      opts.onOpenProviders(providerId);
      return;
    }
    if (demoMode) {
      opts.onOpenProviders?.(providerId);
      return;
    }
    const mod = await import('./provider_onboarding.js');
    if (sig.aborted || !container.isConnected) return;
    const pApi = opts.providerSetupApi ?? mod.createHttpProviderSetupApi(opts.client ?? getDefaultImpClient());
    container.replaceChildren();
    mod.mountProviderOnboarding(container, {
      api: pApi,
      getFilter: () => ({ query: inlineProvFilter, modifiedOnly: false, section: 'providers' }),
      isOffline: () => false,
      setEnabled: async (plugin, enabled) => (await pApi.togglePlugin(plugin, enabled, sig)) ?? true,
      ...(opts.onOpenProviders ? { onOpenSettings: () => { opts.onOpenProviders!('more'); } } : {}),
      signal: sig,
    });
  };

  const renderStep3 = (): void => {
    loadProvidersIfNeeded();
    body.append(
      mkEl(doc, 'h3', 'imp-wb-cloud-title', 'Authenticate providers'),
      mkEl(doc, 'p', 'imp-wb-cloud-copy', 'Connect providers with an API key, device-code OAuth, or the 1-paste loopback callback bridge.'),
    );
    const grid = mkEl(doc, 'div', 'imp-wb-cloud-grid');
    grid.dataset['part'] = 'cloud-auth-tiles';
    const byId = new Map(providerStatuses.map((s) => [s.id.toLowerCase(), s]));
    const slot = inlineProvHost ?? (inlineProvHost = mkEl(doc, 'section', 'imp-wb-cloud-col'));
    slot.dataset['part'] = 'cloud-inline-providers';
    for (const tile of CLOUD_PROVIDER_TILES) {
      const st = byId.get(tile.id);
      const card = mkEl(doc, 'div', 'imp-wb-cloud-card imp-wb-cloud-card-sub');
      card.dataset['part'] = 'cloud-auth-tile';
      card.dataset['provider'] = tile.id;
      const head = mkEl(doc, 'div', 'imp-wb-cloud-sb');
      head.append(
        mkEl(doc, 'span', 'imp-wb-cloud-title', tile.label),
        mkBadge(doc, st?.verified ? 'Verified' : 'Not connected', st?.verified ? 'ok' : 'neutral', 'cloud-auth-badge'),
      );
      card.append(
        head,
        mkEl(doc, 'p', 'imp-wb-cloud-copy', st?.detail ?? tile.hint),
        mkBtn(doc, st?.verified ? 'Manage' : 'Configure', 'secondary', 'configure-cloud-provider', () => {
          void mountInlineProviders(tile.id, slot);
        }, sig),
      );
      grid.append(card);
    }
    body.append(grid, slot);

    if (!demoMode) {
      const cb = doc.createElement('imp-checkbox') as ImpCheckbox;
      cb.checked = transferSecrets;
      cb.dataset['part'] = 'transfer-secrets-toggle';
      cb.setAttribute('aria-label', 'Transfer selected existing credentials (end-to-end encrypted)');
      cb.textContent = 'Transfer selected existing credentials (end-to-end encrypted, OneWay HPKE)';
      cb.addEventListener('imp-change', () => { transferSecrets = Boolean(cb.checked); }, { signal: sig });
      body.append(cb);
    }
    body.append(mkBtn(doc, 'Skip for now', 'ghost', 'skip-cloud-providers', () => setStep(4), sig));
  };

  const renderStep4 = (): void => {
    const rawTarget = connectedTarget?.target_url || lastDisplayUrl;
    const safeTarget = sanitizeStrictHttpsUrl(rawTarget);
    body.append(
      mkEl(doc, 'h3', 'imp-wb-cloud-title', 'Open your Cloud Workbench'),
      mkEl(doc, 'p', 'imp-wb-cloud-copy', safeTarget
        ? `Ready to open ${redactCloudUri(safeTarget)}.`
        : 'Connect an instance in Step 2 to open it directly or migrate local state.'),
    );
    const actions = mkEl(doc, 'div', 'imp-wb-cloud-actions');
    if (safeTarget) {
      actions.append(mkExtLink(doc, safeTarget, 'Open Cloud Workbench ->', 'imp-wb-cloud-cta', 'open-cloud-workbench'));
    }
    if (!demoMode && opts.hasLocalState !== false) {
      const migBtn = mkBtn(
        doc,
        migrationBusy ? 'Mirroring\u2026' : 'Mirror & Migrate Local State',
        'secondary',
        'mirror-migrate-local',
        () => {
          if (api?.startInlineMirror && safeTarget) {
            migrationBusy = true;
            render();
            void api.startInlineMirror({ targetUrl: safeTarget, transferSecrets }, sig)
              .then((snap) => { if (!sig.aborted) { migrationSnap = snap; migrationBusy = false; render(); } })
              .catch((err: unknown) => {
                if (sig.aborted) return;
                migrationBusy = false;
                migrationSnap = {
                  phase: 'error', snapshotProgressPct: 0, lagEvents: 0, parityMatch: false, cutoverEligible: false,
                  error: errMessage(err, 'Could not start mirror.'),
                };
                render();
              });
            return;
          }
          opts.onOpenMigration?.({ targetUrl: safeTarget ?? '', transferSecrets });
        },
        sig,
      );
      migBtn.disabled = migrationBusy;
      actions.append(migBtn);
    }
    body.append(actions);

    if (migrationSnap) {
      const box = mkEl(doc, 'div', 'imp-wb-cloud-card imp-wb-cloud-card-sub');
      box.dataset['part'] = 'cloud-inline-migration';
      const prog = doc.createElement('imp-progress') as ImpProgress;
      prog.max = 100;
      prog.value = Math.max(0, Math.min(100, migrationSnap.snapshotProgressPct));
      prog.label = 'Mirror snapshot progress';
      const verified = migrationSnap.parityMatch && migrationSnap.lagEvents === 0;
      prog.tone = verified ? 'ok' : migrationSnap.error ? 'danger' : 'accent';
      const badgeText = verified
        ? 'SHA-256 Parity Verified'
        : migrationSnap.lagEvents > 0
          ? `Lag: ${migrationSnap.lagEvents} events`
          : 'Parity pending';
      box.append(
        prog,
        mkBadge(doc, badgeText, verified ? 'ok' : migrationSnap.error ? 'danger' : 'warn', 'cloud-inline-parity-badge'),
      );
      if (migrationSnap.error) {
        box.append(mkCallout(doc, 'danger', migrationSnap.error, 'cloud-inline-migration-error'));
      }
      if (api?.cutoverInline && safeTarget && !migrationSnap.cutoverDone) {
        const cutBtn = mkBtn(doc, 'Cutover & Open Cloud Workbench ->', 'primary', 'inline-cutover', () => {
          if (!migrationSnap?.cutoverEligible || migrationBusy) return;
          migrationBusy = true;
          render();
          void api.cutoverInline!({ targetUrl: safeTarget, transferSecrets }, sig)
            .then((snap) => { if (!sig.aborted) { migrationSnap = snap; migrationBusy = false; render(); } })
            .catch((err: unknown) => {
              if (sig.aborted) return;
              migrationBusy = false;
              migrationSnap = { ...migrationSnap!, error: errMessage(err, 'Cutover failed.') };
              render();
            });
        }, sig);
        const eligible = migrationSnap.cutoverEligible && verified && !migrationBusy;
        cutBtn.disabled = !eligible;
        cutBtn.setAttribute('aria-disabled', String(!eligible));
        box.append(cutBtn);
      }
      body.append(box);
    }
  };

  const render = (): void => {
    drawer.dataset['step'] = String(step);
    stepBtns.forEach((b, idx) => {
      const n = idx + 1;
      b.dataset['state'] = n === step ? 'active' : n < step ? 'done' : 'idle';
      if (n === step) b.setAttribute('aria-current', 'step');
      else b.removeAttribute('aria-current');
    });
    body.replaceChildren();
    if (step === 1) renderStep1();
    else if (step === 2) renderStep2();
    else if (step === 3) renderStep3();
    else renderStep4();

    foot.replaceChildren();
    const left = mkEl(doc, 'div', 'imp-wb-cloud-actions');
    if (step > 1) left.append(mkBtn(doc, 'Back', 'ghost', 'cloud-step-back', () => setStep((step - 1) as CloudLauncherStep), sig));
    const right = mkEl(doc, 'div', 'imp-wb-cloud-actions');
    const nextPrimary = step === 3 || (step === 2 && connectPhase === 'ready' && !hasDemoHandoff());
    if (step < 4) right.append(mkBtn(doc, 'Next', nextPrimary ? 'primary' : 'secondary', 'cloud-step-next', () => setStep((step + 1) as CloudLauncherStep), sig));
    else right.append(mkBtn(doc, 'Done', 'secondary', 'cloud-launcher-done', () => close(), sig));
    foot.append(left, right);
  };

  const setStep = (next: CloudLauncherStep): void => {
    if (sig.aborted) return;
    if (step === 2 && next !== 2) stopPolling();
    step = next;
    render();
  };

  const open = (nextStep?: CloudLauncherStep): void => {
    if (sig.aborted) return;
    if (nextStep) step = nextStep;
    syncTopbarOffset();
    loadCatalogIfNeeded();
    render();
    if (typeof drawer.show === 'function') drawer.show();
    else drawer.open = true;
  };

  const close = (): void => {
    stopPolling();
    if (typeof drawer.close === 'function') drawer.close('programmatic');
    else drawer.open = false;
  };

  const dispose = (): void => {
    stopPolling();
    topbarRo?.disconnect();
    observedTopbar = null;
    pendingHandoffUrl = '';
    if (!ac.signal.aborted) ac.abort();
    drawer.remove();
  };

  drawer.addEventListener('imp-close', () => {
    stopPolling();
    opts.onClose?.();
  }, { signal: sig });

  syncTopbarOffset();
  render();

  return {
    element: drawer,
    open,
    close,
    setStep,
    getStep: () => step,
    isOpen: () => Boolean(drawer.open),
    getLaunchUrl: (id) => buildCloudLaunchUrl(manifest, id, selections[id]),
    getDeployCommand: (id) => buildCloudDeployCommand(manifest, id, selections[id]),
    getSelection: (id) => ({ ...selections[id] }),
    getConnectedTarget: () => connectedTarget,
    isTransferSecretsSelected: () => transferSecrets,
    dispose,
  };
}

// ── Settings -> Cloud & Migration (specs/cloud.md, INV-CLOUD-13) ────────────────

export type EgressState = 'normal' | 'warning' | 'conserve';
export type SecretsMode = 'skip' | 'transfer';
export type MigrateRollbackMode = 'auto' | 'source_resume' | 'freeze_reverse' | 'snapshot';
export type CloudSettingsAction = 'health' | 'parity' | 'connect' | 'mirror' | 'cutover' | 'rollback';

export interface PostgresPoolSummary {
  readonly schema: string;
  readonly scope: string;
  readonly max_connections: number;
  readonly statement_cache_capacity: number;
  readonly listen: boolean;
}

export interface FreeTierExpiryNotice {
  readonly expires_months: number;
  readonly deployed_at_utc?: string;
  readonly expires_at_utc?: string;
  readonly days_remaining?: number;
  readonly notice_active: boolean;
  readonly dismissible: boolean;
  readonly dismissed: boolean;
  readonly dismissed_at_utc?: string;
  readonly action_route?: string;
}

export interface CloudHealthSnapshot {
  readonly schema_version: number;
  /** `true` for Owner full metrics; `false` for non-Owner read-only topology summary. */
  readonly full_metrics?: boolean;
  readonly sampled_at_utc: string;
  readonly backend: string;
  readonly cloud_provider: string;
  readonly connect_mode: string;
  readonly ingress_mode: string;
  readonly postgres_mode: string;
  readonly postgres_pool?: PostgresPoolSummary;
  readonly free_tier_expires_months?: number;
  readonly deployed_at_utc?: string;
  readonly free_tier_expiry?: FreeTierExpiryNotice;
  readonly mem_total_bytes?: number;
  readonly mem_available_bytes?: number;
  readonly mem_used_bytes?: number;
  readonly swap_total_bytes?: number;
  readonly swap_free_bytes?: number;
  readonly swap_used_bytes?: number;
  readonly zram_active?: boolean;
  readonly swapfile_active?: boolean;
  readonly disk_total_bytes?: number;
  readonly disk_free_bytes?: number;
  readonly disk_used_bytes?: number;
  readonly egress_billing_timezone?: string;
  readonly egress_month?: string;
  readonly egress_used_bytes?: number;
  readonly egress_cap_bytes?: number;
  readonly egress_warning_bytes?: number;
  readonly egress_conserve_bytes?: number;
  readonly egress_remaining_bytes?: number;
  readonly egress_state: EgressState;
  readonly egress_conserve_enabled?: boolean;
  readonly egress_conserve_active: boolean;
  readonly reboot_required: boolean;
  readonly last_backup_utc?: string;
}

export interface PatchCloudHealthRequest {
  readonly egress_conserve_enabled?: boolean;
  readonly dismiss_free_tier_notice?: boolean;
  readonly sync?: boolean;
}

export const PARITY_SECTION_KEYS = [
  'nodes',
  'node_tags',
  'edges',
  'tables',
  'blobs',
  'policy',
  'ac_protocol',
] as const;
export type ParitySectionKey = (typeof PARITY_SECTION_KEYS)[number];

export interface MirrorEndpointInfo {
  readonly kind: string;
  readonly uri: string;
  readonly store_uid?: string;
  readonly schema?: string;
  readonly scope?: string;
  readonly head_seq: number;
  readonly events_floor_seq?: number;
}

export interface MirrorCounts {
  readonly active_nodes?: number;
  readonly deleted_nodes?: number;
  readonly node_tag_entries?: number;
  readonly edges?: number;
  readonly tables?: number;
  readonly table_rows?: number;
  readonly blobs?: number;
  readonly policy_nodes?: number;
  readonly ac_protocol_nodes?: number;
}

export interface MirrorParityReport {
  readonly algorithm: string;
  readonly verified_at_seq: number;
  readonly verified_at_ms?: number;
  readonly source_digest: string;
  readonly target_digest: string;
  readonly match: boolean;
  readonly mismatch_sections: readonly string[];
  readonly sections: Readonly<Partial<Record<ParitySectionKey, string>>>;
}

export interface MirrorStatus {
  readonly schema_version?: number;
  readonly mirror_id?: string;
  readonly phase: string;
  readonly source?: MirrorEndpointInfo;
  readonly target?: MirrorEndpointInfo;
  readonly snapshot_progress_pct: number;
  readonly lag_events: number;
  readonly lag_ms: number;
  readonly bytes_synced: number;
  readonly include_blobs: boolean;
  readonly redact_secrets: boolean;
  readonly cutover_eligible: boolean;
  readonly counts?: MirrorCounts;
  readonly parity?: MirrorParityReport | null;
  readonly updated_at_ms?: number;
  readonly last_error?: string | null;
}

export interface PendingSecretRef {
  readonly scope: string;
  readonly key: string;
  readonly provider?: string;
}

export interface MigratePlanSummary {
  readonly ok?: boolean;
  readonly eligible?: boolean;
  readonly cutover_eligible?: boolean;
  readonly source?: string;
  readonly target?: string;
  readonly head_seq?: number;
  readonly parity_digest?: string;
  readonly active_turn_count?: number;
  readonly drain_timeout_secs?: number;
  readonly pending_secrets?: readonly PendingSecretRef[];
  readonly pending_provider_logins?: readonly string[];
  readonly rollback_mode?: string;
  readonly reason?: string;
}

export interface MigrationStepView {
  readonly step: number;
  readonly name: string;
  readonly status: 'pending' | 'running' | 'done' | 'failed' | 'skipped';
}

export interface MigrationStatus {
  readonly ok?: boolean;
  readonly status: string;
  readonly phase?: string;
  readonly step?: number;
  readonly steps?: readonly MigrationStepView[];
  readonly source?: string;
  readonly target?: string;
  readonly target_url?: string;
  readonly manifest?: string;
  readonly backup_dir?: string;
  readonly fence_seq?: number;
  readonly promoted_seq?: number;
  readonly target_head_seq?: number;
  readonly new_target_events?: number;
  readonly rollback_mode?: string;
  readonly read_only_fenced?: boolean;
  readonly parity_ok?: boolean;
  readonly rolled_back?: boolean;
  readonly pending_secrets?: readonly PendingSecretRef[];
  readonly pending_provider_logins?: readonly string[];
  readonly error?: string | null;
  readonly last_error?: string | null;
}

export interface OneWayApprovalMeta {
  readonly approval_ref: string;
  readonly params_sha256: string;
  readonly approved_by?: string;
  readonly client_op_id: string;
  readonly confirmed: true;
}

export interface StateMirrorStartParams {
  readonly from?: string;
  readonly to: string;
  readonly mirror_id?: string;
  readonly include_blobs: boolean;
  readonly redact_secrets: boolean;
  readonly follow: boolean;
}

export interface StateMigrateCutoverParams {
  readonly mirror_id?: string;
  readonly from?: string;
  readonly to?: string;
  readonly drain_timeout_secs?: number;
  readonly secrets: SecretsMode;
  readonly secret_keys?: readonly string[];
  readonly include_provider_auth?: readonly string[];
}

export interface StateMigrateRollbackParams {
  readonly manifest?: string;
  readonly mode: MigrateRollbackMode;
}

export type CloudSseEvent =
  | { readonly kind: 'state_mirror_progress'; readonly payload: MirrorStatus }
  | { readonly kind: 'state_migration_progress'; readonly payload: MigrationStatus }
  | { readonly kind: 'store_migrated'; readonly payload: MigrationStatus };

export interface CloudSettingsApi {
  getCatalog?(signal?: AbortSignal): Promise<CloudManifest>;
  getHealth(signal?: AbortSignal): Promise<CloudHealthSnapshot>;
  patchHealth?(req: PatchCloudHealthRequest, signal?: AbortSignal): Promise<CloudHealthSnapshot>;
  probeTarget(targetUrl: string, signal?: AbortSignal): Promise<CloudTargetProbeReport>;
  connectTarget(req: CloudTargetConnectRequest, signal?: AbortSignal): Promise<PinnedCloudTarget>;
  askLeadToDeploy?(prompt: string, signal?: AbortSignal): Promise<{ readonly messageId?: string }>;
  getMirrorStatus(opts?: { readonly verifyDigest?: boolean; readonly mirrorId?: string }, signal?: AbortSignal): Promise<MirrorStatus | null>;
  startMirror(params: StateMirrorStartParams, approval: OneWayApprovalMeta, signal?: AbortSignal): Promise<MirrorStatus>;
  stopMirror(mirrorId?: string, signal?: AbortSignal): Promise<MirrorStatus | null>;
  getMigrationStatus?(signal?: AbortSignal): Promise<MigrationStatus | null>;
  planMigration(params: StateMigrateCutoverParams, signal?: AbortSignal): Promise<MigratePlanSummary>;
  cutoverMigration(params: StateMigrateCutoverParams, approval: OneWayApprovalMeta, signal?: AbortSignal): Promise<MigrationStatus>;
  rollbackMigration(params: StateMigrateRollbackParams, approval: OneWayApprovalMeta, signal?: AbortSignal): Promise<MigrationStatus>;
  subscribeEvents?(onEvent: (ev: CloudSseEvent) => void, signal: AbortSignal): () => void;
}

export interface CloudSettingsOptions {
  readonly api: CloudSettingsApi;
  readonly manifest?: CloudManifest;
  readonly isOwner?: () => boolean;
  readonly getApprovedBy?: () => string | null;
  readonly isOffline?: () => boolean;
  readonly confirmGate?: ImpConfirmGate;
  /** Optional custom confirmation hook (receives the exact `ConfirmIntent` + `OneWayApprovalMeta`). */
  readonly confirm?: (intent: ConfirmIntent, approval: OneWayApprovalMeta) => Promise<boolean>;
  readonly initialTargetUrl?: string;
  readonly initialTransferSecrets?: boolean;
  readonly availableSecrets?: readonly PendingSecretRef[];
  readonly availableProviderLogins?: readonly string[];
  readonly providerStatuses?: readonly CloudProviderTileStatus[];
  readonly onOpenLauncher?: (step?: CloudLauncherStep) => void;
  readonly onOpenSection?: (sectionId: string) => void;
  readonly onSummaryChange?: (summary: { readonly status?: string; readonly tone?: 'on' | 'warn' }) => void;
  readonly signal: AbortSignal;
}

export interface MountedCloudSettings {
  refresh(opts?: { readonly verifyDigest?: boolean }): Promise<void>;
  runAction(action: CloudSettingsAction): Promise<void>;
  applyEvent(ev: CloudSseEvent): void;
  getHealth(): CloudHealthSnapshot | null;
  getMirrorStatus(): MirrorStatus | null;
  getMigrationStatus(): MigrationStatus | null;
  isSecretTransferChecked(): boolean;
  reset(): void;
}

export interface CutoverEligibility {
  readonly eligible: boolean;
  readonly reason: string;
}

export interface ParityBadgeSpec {
  readonly label: string;
  readonly tone: BadgeTone;
  readonly verified: boolean;
  readonly shortDigest: string;
}

export const CLOUD_DEFAULT_PROVIDER_LOGINS: readonly string[] = ['claude', 'codex', 'agy', 'gemini', 'opencode'];
const MIB = 1024 * 1024;
const CUTOVER_STEP_LABELS: readonly string[] = [
  '1. Preflight & single-flight lease',
  '2. Drain & park active turns',
  '3. Write-fence source & snapshot',
  '4. Final delta drain (lag = 0)',
  '5. Verify 7-section SHA-256 parity',
  '6. Optional HPKE credential transfer',
  '7. Promote target & switch config',
  '8. Resume parked turns on target',
];

/** Formats a SHA-256 digest as `sha256:6b86b273…` for compact display. */
export function formatShortDigest(digest: string | null | undefined): string {
  const s = digest?.trim() ?? '';
  if (!s) return MISSING_VALUE;
  const raw = s.startsWith('sha256:') ? s.slice(7) : s;
  return raw.length > 8 ? `sha256:${raw.slice(0, 8)}\u2026` : `sha256:${raw}`;
}

/** Evaluates strict §5.3 `cutover_eligible` invariants and returns an inline reason when blocked. */
export function evaluateCutoverEligibility(status: MirrorStatus | null | undefined): CutoverEligibility {
  if (!status) {
    return { eligible: false, reason: 'Start a live mirror and verify SHA-256 parity before cutover.' };
  }
  if (status.last_error) {
    return { eligible: false, reason: 'Resolve the active mirror error before cutover.' };
  }
  if (status.redact_secrets) {
    return { eligible: false, reason: 'Redacted mirrors cannot be promoted (re-run without secret redaction).' };
  }
  if (!status.include_blobs) {
    return { eligible: false, reason: 'Blob-omitted mirrors cannot be promoted (include blobs to cut over).' };
  }
  if (status.lag_events !== 0) {
    return { eligible: false, reason: `Waiting for lag to reach 0 and SHA-256 parity match (${formatCount(status.lag_events)} events behind).` };
  }
  const parity = status.parity;
  if (!parity) {
    return { eligible: false, reason: 'Waiting for SHA-256 parity verification.' };
  }
  if (parity.match !== true) {
    const secs = parity.mismatch_sections.length > 0 ? ` (${parity.mismatch_sections.join(', ')})` : '';
    return { eligible: false, reason: `SHA-256 parity mismatch${secs}.` };
  }
  if (status.source && parity.verified_at_seq !== status.source.head_seq) {
    return { eligible: false, reason: `Parity digest is stale (verified at seq ${parity.verified_at_seq}, head is ${status.source.head_seq}).` };
  }
  if (status.phase !== 'caught_up') {
    return { eligible: false, reason: `Waiting for mirror phase to reach caught up (currently ${status.phase}).` };
  }
  if (status.cutover_eligible !== true) {
    return { eligible: false, reason: 'Host reports mirror is not yet eligible for cutover.' };
  }
  return { eligible: true, reason: 'Mirror caught up with verified SHA-256 parity.' };
}

/** Computes the §6.2 parity `<imp-badge>` (green iff `parity.match === true && lag_events === 0`). */
export function computeParityBadge(status: MirrorStatus | null | undefined): ParityBadgeSpec {
  const parity = status?.parity;
  const shortDigest = formatShortDigest(parity?.source_digest);
  if (!status || !parity) {
    return { label: 'Parity unverified', tone: 'neutral', verified: false, shortDigest };
  }
  if (parity.match === false) {
    const secs = parity.mismatch_sections.length > 0 ? `: ${parity.mismatch_sections.join(', ')}` : '';
    return { label: `Parity mismatch${secs}`, tone: 'danger', verified: false, shortDigest };
  }
  if (status.lag_events > 0) {
    return { label: `Catching up (${formatCount(status.lag_events)} behind)`, tone: 'warn', verified: false, shortDigest };
  }
  if (parity.match === true && status.lag_events === 0) {
    return { label: 'SHA-256 Parity Verified', tone: 'ok', verified: true, shortDigest };
  }
  return { label: 'Parity pending', tone: 'warn', verified: false, shortDigest };
}

/** Normalizes a rollback mode label (`source-resume` or `source_resume`) to the JSON wire enum. */
export function normalizeRollbackMode(raw: string | null | undefined): MigrateRollbackMode {
  const s = (raw ?? '').trim().toLowerCase().replace(/-/g, '_');
  if (s === 'source_resume' || s === 'freeze_reverse' || s === 'snapshot') return s;
  return 'auto';
}

/** Formats rollback mode + delta count for the persistent 1-click rollback control. */
export function describeRollbackMode(mig: MigrationStatus): { readonly mode: MigrateRollbackMode; readonly label: string } {
  const delta = isNum(mig.new_target_events)
    ? Math.max(0, Math.trunc(mig.new_target_events))
    : (isNum(mig.target_head_seq) && isNum(mig.promoted_seq) ? Math.max(0, Math.trunc(mig.target_head_seq - mig.promoted_seq)) : null);
  const explicit = normalizeRollbackMode(mig.rollback_mode);
  if (explicit === 'snapshot') return { mode: 'snapshot', label: 'snapshot (restore verified pre-cutover backup)' };
  if (explicit === 'freeze_reverse' || (explicit === 'auto' && delta !== null && delta > 0)) {
    const k = delta !== null ? `${formatCount(delta)} new ${delta === 1 ? 'event' : 'events'}` : 'new events';
    return { mode: 'freeze_reverse', label: `freeze-reverse (${k} mirrored back with parity check)` };
  }
  if (explicit === 'source_resume' || delta === 0) {
    return { mode: 'source_resume', label: 'source-resume (0 new writes, < 2 s)' };
  }
  return { mode: 'auto', label: 'auto (source-resume if 0 new writes, else lossless freeze-reverse)' };
}

/** Computes canonical `params_sha256` (via `@imp/core/commands`) and a `OneWay` approval token. */
export async function computeCloudOneWayApproval(
  params: object,
  opts?: { readonly approvedBy?: string | null; readonly clientOpId?: string; readonly approvalRef?: string },
): Promise<OneWayApprovalMeta> {
  const stripped: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(params)) {
    if (k === 'approval_ref' || k === 'params_sha256' || k === 'confirmed' || v === undefined) continue;
    stripped[k] = v;
  }
  const paramsSha256 = await sha256HexCanonicalJson(stripped);
  const clientOpId = opts?.clientOpId?.trim()
    || globalThis.crypto?.randomUUID?.()
    || `cloud-${Date.now().toString(36)}-${paramsSha256.slice(0, 12)}`;
  const approvalRef = opts?.approvalRef?.trim() || `confirm-gate:${clientOpId}`;
  const rawBy = opts?.approvedBy?.trim() ?? '';
  let approvedBy: string | undefined;
  if (rawBy) {
    const bare = rawBy.replace(/^human:/, '').trim();
    if (/^(?:agent|role|node|store):/i.test(rawBy) || !bare) {
      throw Object.assign(new Error('OneWay cloud approval requires a human:* Owner principal.'), { status: 403, code: 'E_APPROVAL_REQUIRED' });
    }
    approvedBy = `human:${bare}`;
  }
  return {
    approval_ref: approvalRef,
    params_sha256: paramsSha256,
    ...(approvedBy ? { approved_by: approvedBy } : {}),
    client_op_id: clientOpId,
    confirmed: true,
  };
}

/** Parses an ephemeral non-`seq` SSE frame (`state_mirror_progress` / `state_migration_progress`). */
export function parseCloudSseFrame(eventName: string, rawData: unknown): CloudSseEvent | null {
  if (eventName !== 'state_mirror_progress' && eventName !== 'state_migration_progress' && eventName !== 'store_migrated') {
    return null;
  }
  let parsed: unknown = rawData;
  if (typeof rawData === 'string') {
    if (!rawData.trim()) return null;
    try { parsed = JSON.parse(rawData); } catch { return null; }
  }
  if (!isObj(parsed)) return null;
  if (eventName === 'state_mirror_progress') {
    if (!isStr(parsed['phase'])) return null;
    const payload: MirrorStatus = {
      ...(parsed as unknown as MirrorStatus),
      phase: parsed['phase'],
      snapshot_progress_pct: isNum(parsed['snapshot_progress_pct']) ? parsed['snapshot_progress_pct'] : 0,
      lag_events: isNum(parsed['lag_events']) ? parsed['lag_events'] : 0,
      lag_ms: isNum(parsed['lag_ms']) ? parsed['lag_ms'] : 0,
      bytes_synced: isNum(parsed['bytes_synced']) ? parsed['bytes_synced'] : 0,
      include_blobs: parsed['include_blobs'] === true,
      redact_secrets: parsed['redact_secrets'] === true,
      cutover_eligible: parsed['cutover_eligible'] === true,
    };
    return { kind: 'state_mirror_progress', payload };
  }
  const status = isStr(parsed['status']) ? parsed['status'] : (isStr(parsed['phase']) ? parsed['phase'] : (eventName === 'store_migrated' ? 'completed' : ''));
  if (!status) return null;
  const payload: MigrationStatus = {
    ...(parsed as unknown as MigrationStatus),
    status,
    ...(eventName === 'store_migrated' ? { read_only_fenced: true } : {}),
  };
  return { kind: eventName, payload };
}

/** Creates the HTTP / Direct-Store API adapter matching `specs/cloud.md` §6.3 and `/api/{cloud,state}/*`. */
export function createHttpCloudSettingsApi(
  client: ImpClient = getDefaultImpClient(),
  opts?: { readonly ssePath?: string },
): CloudSettingsApi {
  const launcher = createHttpCloudLauncherApi(client);
  const ssePath = opts?.ssePath ?? '/api/events';
  const send = <T>(path: string, method: string, body?: unknown, signal?: AbortSignal): Promise<T> =>
    client.json<T>(path, {
      method,
      cache: 'no-store',
      ...(body !== undefined ? { headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) } : {}),
      ...(signal ? { signal } : {}),
    });
  const sendOneWay = async <T>(
    op: string,
    path: string,
    params: object,
    approval: OneWayApprovalMeta,
    signal?: AbortSignal,
  ): Promise<T> => {
    const cleanParams: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(params)) {
      if (v !== undefined) cleanParams[k] = v;
    }
    const ctx = await resolveCloudDirectStore(client, signal);
    if (ctx) {
      const approvedBy = approval.approved_by;
      if (!approvedBy) {
        throw Object.assign(new Error(`${op} requires an authenticated human Owner approver.`), { status: 403, code: 'E_APPROVAL_REQUIRED' });
      }
      const isStoreRef = /^(?:approval|inbox|node):/.test(approval.approval_ref);
      const out = await ctx.ds.dispatchAgentCommand<T>(client, ctx.b, {
        op,
        door: 'one_way',
        params: cleanParams,
        targetActor: CLOUD_COMMAND_TARGET,
        clientOpId: approval.client_op_id,
        approval: { approvedBy, ...(isStoreRef ? { approvalRef: approval.approval_ref } : {}) },
        ...(signal ? { signal } : {}),
      });
      return out.result;
    }
    return send<T>(path, 'POST', {
      ...cleanParams,
      approval_ref: approval.approval_ref,
      params_sha256: approval.params_sha256,
      confirmed: true,
    }, signal);
  };
  const unwrapHealth = (raw: unknown): CloudHealthSnapshot => {
    const h = unwrapEnvelope<unknown>(raw, 'health');
    if (!isObj(h) || !isStr(h['backend'])) {
      throw new Error('Invalid cloud health response.');
    }
    return h as unknown as CloudHealthSnapshot;
  };
  const unwrapMirror = (raw: unknown): MirrorStatus | null => {
    const m = unwrapEnvelope<unknown>(raw, 'status');
    return isObj(m) && isStr(m['phase']) ? (m as unknown as MirrorStatus) : null;
  };

  return {
    ...(launcher.getCatalog ? { getCatalog: launcher.getCatalog } : {}),
    ...(launcher.askLeadToDeploy ? { askLeadToDeploy: launcher.askLeadToDeploy } : {}),
    probeTarget: launcher.probeTarget,
    connectTarget: launcher.connectTarget,
    async getHealth(signal) {
      const ctx = await resolveCloudDirectStore(client, signal);
      if (ctx) {
        const out = await ctx.ds.dispatchAgentCommand<unknown>(client, ctx.b, {
          op: 'cloud.health', door: 'read', params: {}, targetActor: CLOUD_COMMAND_TARGET, ...(signal ? { signal } : {}),
        });
        return unwrapHealth(out.result);
      }
      return send<CloudHealthSnapshot>('/api/cloud/health', 'GET', undefined, signal);
    },
    async patchHealth(req, signal) {
      const ctx = await resolveCloudDirectStore(client, signal);
      if (ctx) {
        const out = await ctx.ds.dispatchAgentCommand<unknown>(client, ctx.b, {
          op: 'cloud.health', door: 'two_way', params: { ...req }, targetActor: CLOUD_COMMAND_TARGET, ...(signal ? { signal } : {}),
        });
        return unwrapHealth(out.result);
      }
      return send<CloudHealthSnapshot>('/api/cloud/health', 'PATCH', req, signal);
    },
    async getMirrorStatus(mOpts, signal) {
      const ctx = await resolveCloudDirectStore(client, signal);
      if (ctx) {
        const out = await ctx.ds.dispatchAgentCommand<unknown>(client, ctx.b, {
          op: 'state.mirror_status',
          door: 'read',
          params: {
            ...(mOpts?.verifyDigest ? { verify_digest: true } : {}),
            ...(mOpts?.mirrorId ? { mirror_id: mOpts.mirrorId } : {}),
          },
          targetActor: CLOUD_COMMAND_TARGET,
          ...(signal ? { signal } : {}),
        });
        return unwrapMirror(out.result);
      }
      const qs = new URLSearchParams();
      if (mOpts?.verifyDigest) qs.set('verify_digest', 'true');
      if (mOpts?.mirrorId) qs.set('mirror_id', mOpts.mirrorId);
      const suffix = qs.toString() ? `?${qs.toString()}` : '';
      const raw = await send<MirrorStatus | null>(`/api/state/mirror${suffix}`, 'GET', undefined, signal);
      return unwrapMirror(raw);
    },
    startMirror: (params, approval, signal) => sendOneWay<MirrorStatus>('state.mirror_start', '/api/state/mirror', params, approval, signal),
    async stopMirror(mirrorId, signal) {
      const params = mirrorId ? { mirror_id: mirrorId } : {};
      const ctx = await resolveCloudDirectStore(client, signal);
      if (ctx) {
        const out = await ctx.ds.dispatchAgentCommand<unknown>(client, ctx.b, {
          op: 'state.mirror_stop', door: 'two_way', params, targetActor: CLOUD_COMMAND_TARGET, ...(signal ? { signal } : {}),
        });
        return unwrapMirror(out.result);
      }
      return send<MirrorStatus | null>('/api/state/mirror/stop', 'POST', params, signal);
    },
    async getMigrationStatus(signal) {
      const ctx = await resolveCloudDirectStore(client, signal);
      if (ctx) return null;
      const raw = await send<MigrationStatus | null>('/api/state/migrate', 'GET', undefined, signal);
      return raw && isObj(raw) && (isStr(raw['status']) || isStr(raw['phase']))
        ? { ...raw, status: isStr(raw['status']) ? raw['status'] : String(raw['phase']) }
        : null;
    },
    async planMigration(params, signal) {
      const ctx = await resolveCloudDirectStore(client, signal);
      if (ctx) {
        const out = await ctx.ds.dispatchAgentCommand<MigratePlanSummary>(client, ctx.b, {
          op: 'state.migrate_plan', door: 'read', params: { ...params }, targetActor: CLOUD_COMMAND_TARGET, ...(signal ? { signal } : {}),
        });
        return out.result;
      }
      return send<MigratePlanSummary>('/api/state/migrate/plan', 'POST', params, signal);
    },
    cutoverMigration: (params, approval, signal) => sendOneWay<MigrationStatus>('state.migrate_cutover', '/api/state/migrate/cutover', params, approval, signal),
    rollbackMigration: (params, approval, signal) => sendOneWay<MigrationStatus>('state.migrate_rollback', '/api/state/migrate/rollback', params, approval, signal),
    subscribeEvents(onEvent, signal) {
      if (signal.aborted || typeof client.openSse !== 'function') return () => {};
      let closed = false;
      let es: ReturnType<ImpClient['openSse']> | null = null;
      const close = (): void => {
        closed = true;
        try { es?.close(); } catch { /* ignore */ }
        es = null;
      };
      const attach = (path: string): void => {
        if (closed || signal.aborted) return;
        const next = client.openSse(path, { signal });
        es = next;
        const bind = (name: 'state_mirror_progress' | 'state_migration_progress' | 'store_migrated'): void => {
          next.addEventListener(name, (ev: Event) => {
            if (closed || signal.aborted) return;
            const frame = parseCloudSseFrame(name, (ev as MessageEvent<unknown>).data);
            if (frame) onEvent(frame);
          });
        };
        bind('state_mirror_progress');
        bind('state_migration_progress');
        bind('store_migrated');
      };
      signal.addEventListener('abort', close, { once: true });
      if (opts?.ssePath || !hasCloudDirectStoreHint()) {
        attach(ssePath);
      } else {
        void resolveCloudDirectStore(client, signal)
          .then((ctx) => {
            attach(ctx ? `${ctx.ds.resolveStoreEntry(ctx.b).storeBase}${'/api' + '/v1/events'}` : ssePath);
          })
          .catch(() => { /* skip retired /api/events when Direct-Store probe fails */ });
      }
      return close;
    },
  };
}

const formatMib = (bytes: number): string =>
  formatNumber(Math.round(bytes / MIB));

const formatBackendLabel = (h: CloudHealthSnapshot): string => {
  const b = (h.backend || '').toLowerCase();
  if (b.includes('postgres') || b === 'pg') return `PostgreSQL 16 \u00b7 ${h.postgres_mode || 'local'}`;
  return 'SQLite';
};

const formatIngressLabel = (h: CloudHealthSnapshot): string => {
  const m = (h.ingress_mode || h.connect_mode || '').toLowerCase();
  if (m.includes('tailscale')) return 'Tailscale \u00b7 0 open ports';
  if (m.includes('pair') || m.includes('tls') || m.includes('caddy')) return 'Auto-TLS \u00b7 Paired';
  return h.ingress_mode && m !== 'unknown' ? h.ingress_mode : 'Local';
};

const phaseBadge = (phase: string): { readonly label: string; readonly tone: BadgeTone } => {
  const p = phase.toLowerCase();
  if (p === 'caught_up') return { label: 'Caught up', tone: 'ok' };
  if (p === 'tailing') return { label: 'Tailing', tone: 'info' };
  if (p === 'snapshotting' || p === 'snapshot' || p === 'running' || p === 'starting') return { label: 'Snapshotting', tone: 'accent' };
  if (p === 'error' || p === 'failed') return { label: 'Error', tone: 'danger' };
  if (p === 'stopped' || p === 'paused') return { label: 'Paused', tone: 'neutral' };
  if (!p || p === 'idle') return { label: 'Idle', tone: 'neutral' };
  return { label: phase, tone: 'neutral' };
};

const isCutoverComplete = (mig: MigrationStatus | null): boolean => {
  if (!mig) return false;
  const s = mig.status.toLowerCase();
  return s === 'completed' || s === 'promoted' || s === 'cutover_complete' || s === 'migrated' || mig.read_only_fenced === true;
};

/** Mounts the 4-card `Settings -> Cloud & Migration` panel (`specs/cloud.md` §6.2). */
export function mountCloudSettings(host: HTMLElement, opts: CloudSettingsOptions): MountedCloudSettings {
  const doc = host.ownerDocument;
  const { api, signal: sig } = opts;
  defineBadge();
  defineButton();
  defineCallout();
  defineCheckbox();
  defineConfirmGate();
  defineInput();
  defineMeter();
  defineProgress();
  defineSwitch();
  ensureCloudStyles(doc);

  const toasts = createWorkingToasts(doc, sig);
  const ownGate = !opts.confirmGate;
  const gate = opts.confirmGate ?? (doc.createElement('imp-confirm-gate') as ImpConfirmGate);
  if (ownGate) {
    gate.id = 'workbench-cloud-confirm';
    gate.reversibility = 'one-way';
    gate.requireTrusted = true;
    (doc.body ?? host).append(gate);
  }

  let manifest: CloudManifest = opts.manifest ?? DEFAULT_CLOUD_MANIFEST;
  let health: CloudHealthSnapshot | null = null;
  let healthError = '';
  let mirror: MirrorStatus | null = null;
  let migration: MigrationStatus | null = null;
  let lastPlan: MigratePlanSummary | null = null;
  let pinnedTarget: PinnedCloudTarget | null = null;
  let probeReport: CloudTargetProbeReport | null = null;
  let targetDraft = opts.initialTargetUrl ?? '';
  let selectedTargetUri = opts.initialTargetUrl ? redactCloudUri(opts.initialTargetUrl) : '';
  let targetNotice: { readonly tone: CalloutTone; readonly text: string } | null = null;
  let mirrorNotice: { readonly tone: CalloutTone; readonly text: string } | null = null;
  let showLauncherCards = false;
  let selectedLauncherProvider: CloudProviderId | null = null;
  let transferSecrets = opts.initialTransferSecrets === true;
  const selectedSecretKeys = new Set<string>();
  const selectedProviderLogins = new Set<string>();
  let busyOp = '';
  let expiryDismissedLocal = false;
  let stopSse: (() => void) | null = null;
  let targetInputEl: ImpInput | null = null;

  const root = mkEl(doc, 'div', 'imp-wb-cloud');
  root.dataset['part'] = 'cloud-settings';
  host.replaceChildren(root);

  const isOwner = (): boolean => {
    if (opts.isOwner && !opts.isOwner()) return false;
    if (health && health.full_metrics === false) return false;
    return true;
  };
  const isOffline = (): boolean => opts.isOffline?.() === true;

  const emitSummary = (): void => {
    if (!opts.onSummaryChange || !health) return;
    if (health.egress_state === 'conserve' || health.egress_conserve_active) {
      opts.onSummaryChange({ status: 'Egress conserve', tone: 'warn' });
    } else if (health.reboot_required) {
      opts.onSummaryChange({ status: 'Reboot needed', tone: 'warn' });
    } else if (health.cloud_provider && health.cloud_provider !== 'unknown') {
      opts.onSummaryChange({ status: health.cloud_provider.toUpperCase(), tone: 'on' });
    } else {
      opts.onSummaryChange({});
    }
  };

  const askOneWayConfirm = async (
    intent: ConfirmIntent,
    approval: OneWayApprovalMeta,
  ): Promise<boolean> => {
    if (sig.aborted) return false;
    if (opts.confirm) return opts.confirm(intent, approval);
    return new Promise<boolean>((resolve) => {
      let settled = false;
      const finish = (ok: boolean): void => {
        if (settled) return;
        settled = true;
        gate.onConfirm = null;
        gate.onCancel = null;
        gate.intent = null;
        gate.removeEventListener('imp-cancel', onCancelEv);
        sig.removeEventListener('abort', onAbort);
        resolve(ok);
      };
      const onCancelEv = (): void => finish(false);
      const onAbort = (): void => { gate.open = false; finish(false); };
      gate.reversibility = 'one-way';
      gate.requireTrusted = true;
      gate.tone = intent.tone;
      gate.requireMatch = '';
      gate.intent = intent;
      gate.title = intent.title;
      gate.description = intent.summary;
      gate.confirmLabel = intent.actionLabel;
      gate.cancelLabel = 'Cancel';
      gate.onConfirm = () => { finish(true); return true; };
      gate.onCancel = () => { finish(false); };
      gate.addEventListener('imp-cancel', onCancelEv, { once: true });
      sig.addEventListener('abort', onAbort, { once: true });
      gate.open = true;
    });
  };

  const ensureSse = (): void => {
    if (stopSse || !isOwner() || !api.subscribeEvents || sig.aborted) return;
    stopSse = api.subscribeEvents((ev) => applyEvent(ev), sig);
  };

  const applyEvent = (ev: CloudSseEvent): void => {
    if (sig.aborted) return;
    if (ev.kind === 'state_mirror_progress') {
      mirror = ev.payload;
      render();
      return;
    }
    migration = ev.payload;
    render();
  };

  const refresh = async (rOpts?: { readonly verifyDigest?: boolean }): Promise<void> => {
    if (sig.aborted) return;
    healthError = '';
    try {
      health = await api.getHealth(sig);
      if (sig.aborted) return;
      emitSummary();
    } catch (err) {
      if (sig.aborted) return;
      healthError = errMessage(err, 'Could not load cloud health.');
    }
    if (isOwner()) {
      ensureSse();
      try {
        const nextMirror = await api.getMirrorStatus(
          {
            ...(rOpts?.verifyDigest ? { verifyDigest: true } : {}),
            ...(mirror?.mirror_id ? { mirrorId: mirror.mirror_id } : {}),
          },
          sig,
        );
        if (!sig.aborted) {
          mirror = nextMirror;
          if (mirrorNotice?.tone === 'danger' || mirrorNotice?.tone === 'warning') mirrorNotice = null;
        }
      } catch (err) {
        if (!sig.aborted && errStatus(err) !== 404) {
          mirrorNotice = { tone: errStatus(err) === 403 ? 'warning' : 'danger', text: errMessage(err, 'Could not load mirror status.') };
        }
      }
      if (api.getMigrationStatus) {
        try {
          const nextMig = await api.getMigrationStatus(sig);
          if (!sig.aborted) migration = nextMig;
        } catch (err) {
          if (!sig.aborted && errStatus(err) !== 404 && errStatus(err) !== 403) {
            mirrorNotice = { tone: 'danger', text: errMessage(err, 'Could not load migration status.') };
          }
        }
      }
    }
    if (!sig.aborted) render();
  };

  const handlePatchHealth = async (patch: PatchCloudHealthRequest): Promise<void> => {
    if (sig.aborted || !isOwner() || busyOp) return;
    if (!api.patchHealth) {
      if (patch.dismiss_free_tier_notice) { expiryDismissedLocal = true; render(); }
      return;
    }
    busyOp = 'health';
    render();
    try {
      health = await api.patchHealth(patch, sig);
      if (patch.dismiss_free_tier_notice) expiryDismissedLocal = true;
      emitSummary();
    } catch (err) {
      healthError = errMessage(err, 'Could not update cloud health setting.');
    } finally {
      busyOp = '';
      if (!sig.aborted) render();
    }
  };

  const handleProbeOrConnect = async (raw: string, connect: boolean): Promise<void> => {
    if (sig.aborted || busyOp) return;
    if (!isOwner()) {
      targetNotice = { tone: 'warning', text: 'Owner access is required to connect a cloud target (403).' };
      render();
      return;
    }
    const parsed = parseCloudTargetInput(raw, { allowPostgresDsn: true });
    if (!parsed.ok) {
      targetNotice = { tone: 'danger', text: parsed.error };
      render();
      return;
    }
    const { kind, targetUrl, displayUrl, pairingToken } = parsed.value;
    if (kind === 'postgres') {
      selectedTargetUri = displayUrl;
      targetDraft = displayUrl;
      const hadPw = targetUrl !== displayUrl;
      targetNotice = {
        tone: hadPw ? 'warning' : 'info',
        text: hadPw
          ? `Selected PostgreSQL target ${displayUrl}. Embedded password was stripped; supply credentials via a 0600 env file on the host.`
          : `Selected PostgreSQL target ${displayUrl} for live mirroring.`,
      };
      render();
      return;
    }
    targetDraft = displayUrl;
    if (targetInputEl) targetInputEl.value = displayUrl;
    busyOp = connect ? 'connect' : 'probe';
    targetNotice = null;
    render();
    try {
      const rep = await api.probeTarget(targetUrl, sig);
      if (sig.aborted) return;
      probeReport = rep;
      if (!rep.ready) {
        targetNotice = { tone: 'warning', text: `Target ${displayUrl} is not ready yet (readyz HTTP ${rep.readyz_status}).` };
        return;
      }
      if (!connect) {
        selectedTargetUri = displayUrl;
        targetNotice = { tone: 'success', text: `Target ready: ${displayUrl}${rep.instance_id ? ` (instance ${rep.instance_id})` : ''}.` };
        return;
      }
      const pinned = await api.connectTarget({
        target_url: targetUrl,
        ...(pairingToken ? { pairing_token: pairingToken } : {}),
        ...(rep.instance_id ? { expected_instance_id: rep.instance_id } : {}),
        ...(rep.store_uid ? { expected_store_uid: rep.store_uid } : {}),
      }, sig);
      if (sig.aborted) return;
      pinnedTarget = pinned;
      selectedTargetUri = redactCloudUri(pinned.target_url);
      targetNotice = { tone: 'success', text: `Connected and pinned ${selectedTargetUri} (${pinned.instance_id}). Credential saved in 0600 SecretStore.` };
      toasts.emit({ title: 'Cloud target connected', tone: 'ok', durationMs: 3000 });
    } catch (err) {
      if (!sig.aborted) {
        targetNotice = { tone: 'danger', text: errMessage(err, 'Could not reach cloud target.', pairingToken) };
      }
    } finally {
      busyOp = '';
      if (!sig.aborted) render();
    }
  };

  const resolveActiveTarget = (): string =>
    selectedTargetUri || (pinnedTarget ? redactCloudUri(pinnedTarget.target_url) : '') || (mirror?.target?.uri ? redactCloudUri(mirror.target.uri) : '');

  const handleStartMirror = async (): Promise<void> => {
    if (sig.aborted || busyOp || isOffline()) return;
    if (!isOwner()) {
      mirrorNotice = { tone: 'danger', text: 'Owner access is required to start a live mirror (403).' };
      render();
      return;
    }
    const to = resolveActiveTarget();
    if (!to) {
      mirrorNotice = { tone: 'warning', text: 'Connect or probe a target above before starting a live mirror.' };
      render();
      return;
    }
    const params: StateMirrorStartParams = {
      ...(mirror?.source?.uri ? { from: mirror.source.uri } : {}),
      to,
      ...(mirror?.mirror_id ? { mirror_id: mirror.mirror_id } : {}),
      include_blobs: true,
      redact_secrets: false,
      follow: true,
    };
    const approval = await computeCloudOneWayApproval(params, { approvedBy: opts.getApprovedBy?.() ?? null });
    const pb = computeParityBadge(mirror);
    const intent: ConfirmIntent = {
      commandId: 'state.mirror_start',
      title: 'Start live state mirror?',
      summary: `Streams a full snapshot and live events to ${redactCloudUri(to)} (including blobs, excluding secrets).`,
      target: redactCloudUri(to),
      actionLabel: 'Start Live Mirror',
      tone: 'warn',
      capabilities: ['state.write'],
      details: [
        { key: 'Target', value: redactCloudUri(to) },
        { key: 'Parity status', value: pb.label },
        { key: 'Secrets', value: 'Excluded (never copied by mirror)' },
        { key: 'approval_ref', value: approval.approval_ref },
        { key: 'params_sha256', value: approval.params_sha256 },
      ],
      caller: { source: 'pointer', actorLabel: approval.approved_by ?? 'Owner', paneId: null, tainted: false },
    };
    if (!(await askOneWayConfirm(intent, approval)) || sig.aborted) return;
    busyOp = 'mirror_start';
    mirrorNotice = null;
    render();
    try {
      mirror = await api.startMirror(params, approval, sig);
      ensureSse();
      toasts.emit({ title: 'Live mirror started', tone: 'ok', durationMs: 3000 });
    } catch (err) {
      if (!sig.aborted) {
        mirrorNotice = { tone: 'danger', text: errMessage(err, 'Could not start live mirror.') };
      }
    } finally {
      busyOp = '';
      if (!sig.aborted) render();
    }
  };

  const handleVerifyParity = async (): Promise<void> => {
    if (sig.aborted || busyOp || !isOwner()) return;
    busyOp = 'parity';
    mirrorNotice = null;
    render();
    try {
      await refresh({ verifyDigest: true });
    } finally {
      busyOp = '';
      if (!sig.aborted) render();
    }
  };

  const handleStopMirror = async (): Promise<void> => {
    if (sig.aborted || busyOp || !isOwner()) return;
    busyOp = 'mirror_stop';
    mirrorNotice = null;
    render();
    try {
      const next = await api.stopMirror(mirror?.mirror_id, sig);
      if (!sig.aborted && next) mirror = next;
      mirrorNotice = { tone: 'info', text: 'Live mirror paused. Watermark preserved for idempotent resume.' };
    } catch (err) {
      if (!sig.aborted) mirrorNotice = { tone: 'danger', text: errMessage(err, 'Could not stop mirror.') };
    } finally {
      busyOp = '';
      if (!sig.aborted) render();
    }
  };

  const buildCutoverParams = (): StateMigrateCutoverParams => {
    const to = resolveActiveTarget();
    const secrets: SecretsMode = transferSecrets ? 'transfer' : 'skip';
    const keys = [...selectedSecretKeys].sort();
    const provs = [...selectedProviderLogins].sort();
    return {
      ...(mirror?.mirror_id ? { mirror_id: mirror.mirror_id } : {}),
      ...(mirror?.source?.uri ? { from: mirror.source.uri } : {}),
      ...(to ? { to } : {}),
      drain_timeout_secs: 15,
      secrets,
      ...(secrets === 'transfer' && keys.length > 0 ? { secret_keys: keys } : {}),
      ...(secrets === 'transfer' && provs.length > 0 ? { include_provider_auth: provs } : {}),
    };
  };

  const handleCutover = async (): Promise<void> => {
    if (sig.aborted || busyOp || isOffline()) return;
    if (!isOwner()) {
      mirrorNotice = { tone: 'danger', text: 'Owner access is required to run state cutover (403).' };
      render();
      return;
    }
    const elig = evaluateCutoverEligibility(mirror);
    if (!elig.eligible) {
      mirrorNotice = { tone: 'warning', text: elig.reason };
      render();
      return;
    }
    const params = buildCutoverParams();
    busyOp = 'plan';
    mirrorNotice = null;
    render();
    let plan: MigratePlanSummary;
    try {
      plan = await api.planMigration(params, sig);
      lastPlan = plan;
    } catch (err) {
      busyOp = '';
      if (!sig.aborted) {
        mirrorNotice = { tone: 'danger', text: errMessage(err, 'Cutover preflight plan failed.') };
        render();
      }
      return;
    }
    busyOp = '';
    if (sig.aborted) return;
    if (plan.eligible === false || plan.cutover_eligible === false) {
      mirrorNotice = { tone: 'warning', text: plan.reason || 'Cutover preflight reported mirror is not eligible.' };
      render();
      return;
    }
    render();

    const approval = await computeCloudOneWayApproval(params, { approvedBy: opts.getApprovedBy?.() ?? null });
    const srcLabel = redactCloudUri(plan.source ?? mirror?.source?.uri ?? 'local');
    const dstLabel = redactCloudUri(plan.target ?? params.to ?? 'target');
    const headSeq = plan.head_seq ?? mirror?.source?.head_seq;
    const digest = plan.parity_digest ?? mirror?.parity?.source_digest ?? '';
    const drainSecs = plan.drain_timeout_secs ?? 15;
    const pb = computeParityBadge(mirror);
    const secretSummary = params.secrets === 'transfer'
      ? `transfer (HPKE sealed: ${params.secret_keys?.length ?? 0} keys, ${params.include_provider_auth?.length ?? 0} CLI logins)`
      : 'skip (default; 0 secret bytes leave source)';
    const intent: ConfirmIntent = {
      commandId: 'state.migrate_cutover',
      title: 'Cut over live state to target?',
      summary: `Drains active turns (<= ${drainSecs} s), write-fences source read-only, verifies SHA-256 parity, and promotes ${dstLabel}.`,
      target: dstLabel,
      actionLabel: 'Confirm Cutover',
      tone: 'danger',
      capabilities: ['state.write', 'state.write:config'],
      details: [
        { key: 'Source -> Target', value: `${srcLabel} -> ${dstLabel}` },
        { key: 'head_seq', value: headSeq !== undefined ? String(headSeq) : MISSING_VALUE },
        { key: 'Parity status', value: `${pb.label} (${formatShortDigest(digest)})` },
        { key: 'Active turns to park', value: String(plan.active_turn_count ?? 0) },
        { key: 'Estimated drain', value: `<= ${drainSecs} s` },
        { key: 'Secrets mode', value: secretSummary },
        { key: 'Source retention', value: 'Kept read-only fenced with verified backup' },
        { key: 'approval_ref', value: approval.approval_ref },
        { key: 'params_sha256', value: approval.params_sha256 },
      ],
      caller: { source: 'pointer', actorLabel: approval.approved_by ?? 'Owner', paneId: null, tainted: false },
    };
    if (!(await askOneWayConfirm(intent, approval)) || sig.aborted) return;

    busyOp = 'cutover';
    render();
    try {
      migration = await api.cutoverMigration(params, approval, sig);
      mirrorNotice = { tone: 'success', text: 'Cutover completed. Previous source stays read-only fenced for 1-click rollback.' };
      toasts.emit({ title: 'Cutover completed', tone: 'ok', durationMs: 3500 });
    } catch (err) {
      if (!sig.aborted) {
        const st = errStatus(err);
        mirrorNotice = {
          tone: 'danger',
          text: st === 403
            ? `Forbidden (403): ${errMessage(err, 'Owner approval required for cutover.')}`
            : errMessage(err, 'Cutover failed; source remains protected.'),
        };
      }
    } finally {
      busyOp = '';
      if (!sig.aborted) render();
    }
  };

  const handleRollback = async (): Promise<void> => {
    if (sig.aborted || busyOp || isOffline()) return;
    if (!isOwner()) {
      mirrorNotice = { tone: 'danger', text: 'Owner access is required to roll back migration (403).' };
      render();
      return;
    }
    const rb = migration ? describeRollbackMode(migration) : { mode: 'auto' as const, label: 'auto' };
    const params: StateMigrateRollbackParams = {
      ...(migration?.manifest ? { manifest: migration.manifest } : {}),
      mode: rb.mode,
    };
    const approval = await computeCloudOneWayApproval(params, { approvedBy: opts.getApprovedBy?.() ?? null });
    const targetLabel = redactCloudUri(migration?.target_url ?? migration?.target ?? resolveActiveTarget() ?? 'target');
    const pb = computeParityBadge(mirror);
    const intent: ConfirmIntent = {
      commandId: 'state.migrate_rollback',
      title: 'Roll back to previous instance?',
      summary: `Fences ${targetLabel || 'the target'} without bumping head_seq and restores the previous source via ${rb.label}.`,
      target: targetLabel || 'previous instance',
      actionLabel: 'Confirm Rollback',
      tone: 'danger',
      capabilities: ['state.write', 'state.write:config'],
      details: [
        { key: 'Target', value: targetLabel || MISSING_VALUE },
        { key: 'Rollback mode', value: rb.label },
        { key: 'Parity status', value: pb.label },
        { key: 'approval_ref', value: approval.approval_ref },
        { key: 'params_sha256', value: approval.params_sha256 },
      ],
      caller: { source: 'pointer', actorLabel: approval.approved_by ?? 'Owner', paneId: null, tainted: false },
    };
    if (!(await askOneWayConfirm(intent, approval)) || sig.aborted) return;

    busyOp = 'rollback';
    mirrorNotice = null;
    render();
    try {
      migration = await api.rollbackMigration(params, approval, sig);
      mirrorNotice = { tone: 'success', text: 'Rollback completed. Previous instance restored live.' };
      toasts.emit({ title: 'Rollback completed', tone: 'ok', durationMs: 3500 });
    } catch (err) {
      if (!sig.aborted) {
        mirrorNotice = { tone: 'danger', text: errMessage(err, 'Rollback failed.') };
      }
    } finally {
      busyOp = '';
      if (!sig.aborted) render();
    }
  };

  const buildMeterTile = (
    label: string,
    used: number,
    total: number,
    part: string,
    extra?: { readonly warnAt?: number; readonly dangerAt?: number; readonly caption?: string },
  ): HTMLElement => {
    const box = mkEl(doc, 'div', 'imp-wb-cloud-card imp-wb-cloud-card-sub');
    box.dataset['part'] = part;
    const meter = doc.createElement('imp-meter') as ImpMeter;
    meter.label = label;
    meter.format = 'percent';
    meter.min = 0;
    meter.max = Math.max(1, total);
    meter.value = total > 0 ? Math.max(0, Math.min(total, used)) : 0;
    if (total > 0) {
      if (extra?.warnAt !== undefined) meter.warnAt = extra.warnAt;
      if (extra?.dangerAt !== undefined) meter.dangerAt = extra.dangerAt;
    } else {
      meter.tone = 'neutral';
    }
    box.append(
      meter,
      mkEl(doc, 'span', 'imp-wb-cloud-copy imp-wb-cloud-ltr', extra?.caption ?? `${formatBytes(used, { base: 'iec' })} / ${formatBytes(total, { base: 'iec' })}`),
    );
    return box;
  };

  const renderHealthCard = (owner: boolean): HTMLElement => {
    const card = mkEl(doc, 'section', 'imp-wb-cloud-card');
    card.dataset['part'] = 'cloud-health-card';
    const head = mkEl(doc, 'div', 'imp-wb-cloud-sb');
    const titleRow = mkEl(doc, 'div', 'imp-wb-cloud-row');
    titleRow.append(mkEl(doc, 'h3', 'imp-wb-cloud-title', 'Current Instance & Free-Tier Health'));
    if (!owner) titleRow.append(mkBadge(doc, 'Read-only topology', 'neutral', 'cloud-readonly-badge'));
    const actions = mkEl(doc, 'div', 'imp-wb-cloud-actions');
    actions.append(
      mkBtn(doc, 'Refresh', 'ghost', 'refresh-cloud-health', () => { void refresh(); }, sig, Boolean(busyOp)),
      mkBtn(doc, 'Updates', 'ghost', 'open-updates-settings', () => opts.onOpenSection?.('updates'), sig),
    );
    head.append(titleRow, actions);
    card.append(head);

    if (healthError) {
      card.append(mkCallout(doc, 'danger', healthError, 'cloud-health-error'));
    }
    if (!health) {
      if (!healthError) {
        card.append(mkEl(doc, 'p', 'imp-wb-cloud-copy', 'Loading instance health\u2026'));
      }
      return card;
    }

    const badges = mkEl(doc, 'div', 'imp-wb-cloud-row');
    badges.append(
      mkBadge(doc, formatBackendLabel(health), 'info', 'cloud-backend-badge'),
      mkBadge(doc, health.cloud_provider && health.cloud_provider !== 'unknown' ? health.cloud_provider.toUpperCase() : 'Local host', 'neutral', 'cloud-provider-badge'),
      mkBadge(doc, formatIngressLabel(health), (health.ingress_mode || '').toLowerCase().includes('tailscale') ? 'ok' : 'info', 'cloud-ingress-badge'),
    );
    if (health.egress_state === 'conserve' || health.egress_conserve_active) {
      badges.append(mkBadge(doc, 'Egress conserve', 'danger', 'cloud-egress-badge'));
    } else if (health.egress_state === 'warning') {
      badges.append(mkBadge(doc, 'Egress warning', 'warn', 'cloud-egress-badge'));
    }
    if (health.reboot_required) {
      badges.append(mkBadge(doc, 'Security reboot required', 'warn', 'cloud-reboot-badge'));
    }
    card.append(badges);

    if (!owner || health.full_metrics === false) {
      card.append(mkEl(doc, 'p', 'imp-wb-cloud-copy', 'Full resource meters, target pairing, and state migration controls are restricted to the instance Owner.'));
      return card;
    }

    const exp = health.free_tier_expiry;
    if (exp && exp.expires_months > 0 && !exp.dismissed && !expiryDismissedLocal) {
      const days = exp.days_remaining;
      if (exp.notice_active || (isNum(days) && days <= 30)) {
        const msg = isNum(days)
          ? (days >= 0 ? `Free tier expires in ${days} ${days === 1 ? 'day' : 'days'}.` : `Free tier expired ${Math.abs(days)} ${Math.abs(days) === 1 ? 'day' : 'days'} ago.`)
          : `${exp.expires_months}-month free tier is nearing expiry.`;
        const co = mkCallout(doc, 'warning', msg, 'cloud-expiry-notice', 'Free-tier expiry');
        if (exp.dismissible !== false) {
          const disBtn = mkBtn(doc, 'Dismiss', 'ghost', 'dismiss-expiry-notice', () => { void handlePatchHealth({ dismiss_free_tier_notice: true }); }, sig, Boolean(busyOp));
          disBtn.dataset['slot'] = 'actions';
          co.append(disBtn);
        }
        card.append(co);
      } else if (isNum(days)) {
        card.append(mkEl(doc, 'p', 'imp-wb-cloud-copy', `Free tier: ${days} days remaining (${exp.expires_months}-month window).`));
      }
    }

    const memTotal = health.mem_total_bytes ?? 0;
    const memUsed = health.mem_used_bytes ?? Math.max(0, memTotal - (health.mem_available_bytes ?? 0));
    const swapTotal = health.swap_total_bytes ?? 0;
    const swapUsed = health.swap_used_bytes ?? Math.max(0, swapTotal - (health.swap_free_bytes ?? 0));
    const diskTotal = health.disk_total_bytes ?? 0;
    const diskUsed = health.disk_used_bytes ?? Math.max(0, diskTotal - (health.disk_free_bytes ?? 0));
    const metrics = mkEl(doc, 'div', 'imp-wb-cloud-metrics');
    metrics.append(
      buildMeterTile('RAM', memUsed, memTotal, 'cloud-meter-ram', { warnAt: memTotal * 0.75, dangerAt: memTotal * 0.9 }),
      buildMeterTile(
        health.zram_active ? 'Swap (zram active)' : 'Swap',
        swapUsed,
        swapTotal,
        'cloud-meter-swap',
        { warnAt: swapTotal * 0.7, dangerAt: swapTotal * 0.9 },
      ),
      buildMeterTile('Persistent disk', diskUsed, diskTotal, 'cloud-meter-disk', { warnAt: diskTotal * 0.8, dangerAt: diskTotal * 0.9 }),
    );
    const egCap = health.egress_cap_bytes ?? 0;
    const egUsed = health.egress_used_bytes ?? 0;
    if (egCap > 0) {
      metrics.append(buildMeterTile('Monthly egress', egUsed, egCap, 'cloud-meter-egress', {
        warnAt: health.egress_warning_bytes ?? 750 * MIB,
        dangerAt: health.egress_conserve_bytes ?? 900 * MIB,
        caption: `${formatMib(egUsed)} / ${formatMib(egCap)} MiB${health.egress_month ? ` (${health.egress_month})` : ''}`,
      }));
    }
    card.append(metrics);

    if (egCap > 0) {
      const swRow = mkEl(doc, 'div', 'imp-wb-cloud-switch-row');
      swRow.append(mkEl(doc, 'span', 'imp-wb-cloud-copy', 'Pause non-essential background blob/trace egress at 900 MiB (interactive chat & migrations stay open).'));
      const sw = doc.createElement('imp-switch') as ImpSwitch;
      sw.checked = health.egress_conserve_enabled === true;
      sw.disabled = Boolean(busyOp) || !api.patchHealth;
      sw.dataset['part'] = 'cloud-egress-conserve-toggle';
      sw.setAttribute('aria-label', 'Enable monthly egress conserve guard');
      sw.addEventListener('imp-change', () => {
        void handlePatchHealth({ egress_conserve_enabled: Boolean(sw.checked) });
      }, { signal: sig });
      swRow.append(sw);
      card.append(swRow);
    }

    const metaParts: string[] = [];
    if (health.postgres_pool) {
      metaParts.push(`PG pool: max ${health.postgres_pool.max_connections} (${health.postgres_pool.schema}/${health.postgres_pool.scope})`);
    }
    metaParts.push(`Last verified backup: ${health.last_backup_utc ? formatDate(health.last_backup_utc) : MISSING_VALUE}`);
    const metaEl = mkEl(doc, 'p', 'imp-wb-cloud-copy', metaParts.join(' \u00b7 '));
    metaEl.dataset['part'] = 'cloud-health-meta';
    card.append(metaEl);
    return card;
  };

  const hasReadyTarget = (): boolean =>
    Boolean(pinnedTarget || probeReport?.ready || selectedTargetUri || mirror?.target?.uri);

  const isMirrorActive = (): boolean => {
    if (!mirror) return false;
    const p = mirror.phase.toLowerCase();
    return p !== 'idle' && p !== 'stopped' && p !== 'paused' && p !== 'error' && p !== 'failed';
  };

  const renderTargetCard = (): HTMLElement => {
    const card = mkEl(doc, 'section', 'imp-wb-cloud-card');
    card.dataset['part'] = 'cloud-target-card';
    const head = mkEl(doc, 'div', 'imp-wb-cloud-sb');
    head.append(mkEl(doc, 'h3', 'imp-wb-cloud-title', 'Launch or Connect Target'));
    const actions = mkEl(doc, 'div', 'imp-wb-cloud-actions');
    const toggleBtn = mkBtn(
      doc,
      showLauncherCards ? 'Hide free-tier cards' : 'Show free-tier cards',
      'ghost',
      'toggle-launcher-cards',
      () => {
        showLauncherCards = !showLauncherCards;
        if (showLauncherCards && api.getCatalog && !opts.manifest) {
          void api.getCatalog(sig).then((m) => { if (!sig.aborted) { manifest = m; render(); } }).catch(() => {});
        }
        render('toggle-launcher-cards');
      },
      sig,
    );
    toggleBtn.setAttribute('aria-expanded', String(showLauncherCards));
    actions.append(toggleBtn);
    if (opts.onOpenLauncher) {
      actions.append(mkBtn(doc, 'Set up on Cloud (Free Tier)', 'secondary', 'open-cloud-launcher', () => opts.onOpenLauncher?.(1), sig));
    }
    head.append(actions);
    card.append(
      head,
      mkEl(doc, 'p', 'imp-wb-cloud-copy', 'Paste a pairing link, an existing https:// Impromptu URL, or a PostgreSQL DSN (credentials stripped; never saved to localStorage).'),
    );

    const field = mkEl(doc, 'div', 'imp-wb-cloud-field');
    const lbl = mkEl(doc, 'label', 'imp-wb-cloud-label', 'Target URL, pairing link, or DSN');
    lbl.setAttribute('for', 'imp-wb-cloud-settings-target');
    const inp = doc.createElement('imp-input') as ImpInput;
    inp.id = 'imp-wb-cloud-settings-target';
    inp.type = 'password';
    inp.size = 'sm';
    inp.placeholder = 'https://\u2026 or postgres://\u2026';
    inp.value = targetDraft;
    inp.dataset['part'] = 'cloud-settings-target-input';
    inp.dataset['impSecret'] = '1';
    inp.setAttribute('autocomplete', 'off');
    inp.setAttribute('aria-label', 'Paste pairing link or connect target');
    inp.addEventListener('imp-input', () => { targetDraft = inp.value; }, { signal: sig });
    targetInputEl = inp;

    const connectVariant: ButtonVariant = !hasReadyTarget() && !isCutoverComplete(migration) ? 'primary' : 'secondary';
    const row = mkEl(doc, 'div', 'imp-wb-cloud-row');
    row.append(
      inp,
      mkBtn(doc, busyOp === 'probe' ? 'Probing\u2026' : 'Probe', 'secondary', 'probe-cloud-target', () => { void handleProbeOrConnect(inp.value, false); }, sig, Boolean(busyOp)),
      mkBtn(doc, busyOp === 'connect' ? 'Connecting\u2026' : 'Connect Target', connectVariant, 'connect-cloud-target', () => { void handleProbeOrConnect(inp.value, true); }, sig, Boolean(busyOp)),
    );
    field.append(lbl, row);
    card.append(field);

    if (pinnedTarget) {
      const pin = mkEl(doc, 'p', 'imp-wb-cloud-mono', `Pinned: ${redactCloudUri(pinnedTarget.target_url)} \u00b7 instance_id=${pinnedTarget.instance_id}${pinnedTarget.store_uid ? ` \u00b7 store_uid=${pinnedTarget.store_uid}` : ''}`);
      pin.dataset['part'] = 'cloud-pinned-target';
      card.append(pin);
    } else if (probeReport?.ready) {
      const pr = mkEl(doc, 'p', 'imp-wb-cloud-mono', `Probed ready: ${redactCloudUri(probeReport.target_url)}${probeReport.instance_id ? ` \u00b7 instance_id=${probeReport.instance_id}` : ''}`);
      pr.dataset['part'] = 'cloud-probed-target';
      card.append(pr);
    }
    if (targetNotice) card.append(mkCallout(doc, targetNotice.tone, targetNotice.text, 'cloud-target-notice'));
    if (showLauncherCards) {
      card.append(renderCloudProviderCards(doc, {
        manifest,
        selectedProvider: selectedLauncherProvider,
        onSelectProvider: (next) => { selectedLauncherProvider = next; },
        ...(api.askLeadToDeploy
          ? { onDeployWithLead: async (_id, prompt) => { await api.askLeadToDeploy!(prompt, sig); } }
          : {}),
        signal: sig,
      }));
    }
    return card;
  };

  const renderMirrorCard = (): HTMLElement => {
    const card = mkEl(doc, 'section', 'imp-wb-cloud-card');
    card.dataset['part'] = 'cloud-mirror-card';
    const head = mkEl(doc, 'div', 'imp-wb-cloud-sb');
    const titleRow = mkEl(doc, 'div', 'imp-wb-cloud-row');
    titleRow.append(mkEl(doc, 'h3', 'imp-wb-cloud-title', 'Live State Mirror, Cutover & Rollback'));
    const ph = phaseBadge(mirror?.phase ?? 'idle');
    titleRow.append(mkBadge(doc, ph.label, ph.tone, 'cloud-mirror-phase'));
    const pb = computeParityBadge(mirror);
    const parityEl = mkBadge(doc, pb.label, pb.tone, 'cloud-parity-badge');
    parityEl.dataset['verified'] = String(pb.verified);
    parityEl.dataset['tone'] = pb.tone;
    titleRow.append(parityEl);
    head.append(titleRow);
    card.append(head);

    const ctrls = mkEl(doc, 'div', 'imp-wb-cloud-actions');
    const dis = Boolean(busyOp) || isOffline();
    const startVariant: ButtonVariant = hasReadyTarget() && !isMirrorActive() && !isCutoverComplete(migration) ? 'primary' : 'secondary';
    ctrls.append(
      mkBtn(doc, busyOp === 'mirror_start' ? 'Starting\u2026' : 'Start Live Mirror', startVariant, 'start-live-mirror', () => { void handleStartMirror(); }, sig, dis),
      mkBtn(doc, busyOp === 'parity' ? 'Verifying\u2026' : 'Verify Parity Now', 'secondary', 'verify-parity', () => { void handleVerifyParity(); }, sig, dis),
      mkBtn(doc, busyOp === 'mirror_stop' ? 'Stopping\u2026' : 'Pause / Stop Mirror', 'ghost', 'stop-mirror', () => { void handleStopMirror(); }, sig, dis || !mirror),
    );
    card.append(ctrls);

    if (mirror) {
      const prog = doc.createElement('imp-progress') as ImpProgress;
      prog.max = 100;
      prog.value = Math.max(0, Math.min(100, mirror.snapshot_progress_pct));
      prog.label = 'Snapshot progress';
      prog.tone = pb.verified ? 'ok' : mirror.last_error ? 'danger' : 'accent';
      prog.dataset['part'] = 'cloud-mirror-progress';
      card.append(prog);

      const grid = mkEl(doc, 'div', 'imp-wb-cloud-metrics');
      const stat = (lbl: string, val: string, part: string, sub?: string): HTMLElement => {
        const b = mkEl(doc, 'div', 'imp-wb-cloud-card imp-wb-cloud-card-sub');
        b.dataset['part'] = part;
        b.append(mkEl(doc, 'span', 'imp-wb-cloud-label', lbl), mkEl(doc, 'span', 'imp-wb-cloud-val', val));
        if (sub) b.append(mkEl(doc, 'span', 'imp-wb-cloud-mono', sub));
        return b;
      };
      grid.append(
        stat('Snapshot', `${Math.round(mirror.snapshot_progress_pct)}%`, 'cloud-stat-progress'),
        stat('Lag events', formatCount(mirror.lag_events), 'cloud-stat-lag-events'),
        stat('Lag time', formatDuration(mirror.lag_ms), 'cloud-stat-lag-ms'),
        stat('Bytes synced', formatBytes(mirror.bytes_synced, { base: 'iec' }), 'cloud-stat-bytes', `${formatNumber(mirror.bytes_synced)} B`),
      );
      card.append(grid);

      if (mirror.counts) {
        const c = mirror.counts;
        const countLine = [
          c.active_nodes !== undefined ? `${formatCount(c.active_nodes)} nodes` : '',
          c.deleted_nodes !== undefined ? `${formatCount(c.deleted_nodes)} deleted` : '',
          c.edges !== undefined ? `${formatCount(c.edges)} edges` : '',
          c.table_rows !== undefined ? `${formatCount(c.table_rows)} table rows` : '',
          c.blobs !== undefined ? `${formatCount(c.blobs)} blobs` : '',
        ].filter(Boolean).join(' \u00b7 ');
        if (countLine) {
          const ce = mkEl(doc, 'p', 'imp-wb-cloud-copy', countLine);
          ce.dataset['part'] = 'cloud-mirror-counts';
          card.append(ce);
        }
      }

      if (mirror.parity) {
        const det = mkEl(doc, 'details', 'imp-wb-cloud-details');
        det.dataset['part'] = 'cloud-parity-sections';
        det.append(mkEl(doc, 'summary', undefined, `7-section parity digests (${pb.shortDigest})`));
        const ul = mkEl(doc, 'ul', 'imp-wb-cloud-list');
        for (const key of PARITY_SECTION_KEYS) {
          const li = mkEl(doc, 'li', 'imp-wb-cloud-mono', `${key}: ${mirror.parity.sections[key] ?? MISSING_VALUE}`);
          li.dataset['section'] = key;
          ul.append(li);
        }
        det.append(ul);
        card.append(det);
      }

      if (mirror.last_error) {
        card.append(mkCallout(doc, 'danger', mirror.last_error, 'cloud-mirror-error'));
      }
    }

    // Explicit opt-in HPKE credential transfer (default off; zero secret values ever displayed).
    const secBox = mkEl(doc, 'div', 'imp-wb-cloud-col');
    secBox.dataset['part'] = 'cloud-secret-transfer';
    const secCb = doc.createElement('imp-checkbox') as ImpCheckbox;
    secCb.checked = transferSecrets;
    secCb.disabled = dis;
    secCb.dataset['part'] = 'cloud-secret-transfer-checkbox';
    secCb.setAttribute('aria-label', 'Transfer selected provider credentials (end-to-end encrypted)');
    secCb.textContent = 'Transfer selected provider credentials (end-to-end encrypted)';
    secCb.addEventListener('imp-change', () => {
      transferSecrets = Boolean(secCb.checked);
      render();
    }, { signal: sig });
    secBox.append(secCb);
    if (transferSecrets) {
      const list = mkEl(doc, 'div', 'imp-wb-cloud-card imp-wb-cloud-card-sub');
      list.dataset['part'] = 'cloud-secret-transfer-list';
      list.append(mkEl(doc, 'p', 'imp-wb-cloud-copy', 'Sealed via hpke-p256-hkdf-sha256-aes256gcm (--secrets=transfer). Only identifiers are shown; secret values are never displayed.'));
      const secrets = opts.availableSecrets ?? lastPlan?.pending_secrets ?? [];
      for (const s of secrets) {
        const cb = doc.createElement('imp-checkbox') as ImpCheckbox;
        cb.checked = selectedSecretKeys.has(s.key);
        cb.dataset['part'] = 'cloud-secret-key-checkbox';
        cb.dataset['secretKey'] = s.key;
        cb.textContent = `${s.key} (${s.provider ?? s.scope})`;
        cb.addEventListener('imp-change', () => {
          if (cb.checked) selectedSecretKeys.add(s.key); else selectedSecretKeys.delete(s.key);
        }, { signal: sig });
        list.append(cb);
      }
      const logins = opts.availableProviderLogins ?? lastPlan?.pending_provider_logins ?? CLOUD_DEFAULT_PROVIDER_LOGINS;
      const provRow = mkEl(doc, 'div', 'imp-wb-cloud-row');
      for (const p of logins) {
        const cb = doc.createElement('imp-checkbox') as ImpCheckbox;
        cb.checked = selectedProviderLogins.has(p);
        cb.dataset['part'] = 'cloud-provider-auth-checkbox';
        cb.dataset['provider'] = p;
        cb.textContent = `${p} CLI`;
        cb.addEventListener('imp-change', () => {
          if (cb.checked) selectedProviderLogins.add(p); else selectedProviderLogins.delete(p);
        }, { signal: sig });
        provRow.append(cb);
      }
      list.append(provRow);
      secBox.append(list);
    }
    card.append(secBox);

    // Gated Cutover button.
    const elig = evaluateCutoverEligibility(mirror);
    const cutDis = !elig.eligible || dis;
    const cutRow = mkEl(doc, 'div', 'imp-wb-cloud-row');
    const cutBtn = mkBtn(
      doc,
      busyOp === 'cutover' ? 'Cutting over\u2026' : busyOp === 'plan' ? 'Planning\u2026' : 'Cutover to Target',
      'danger',
      'cutover-to-target',
      () => { void handleCutover(); },
      sig,
      cutDis,
    );
    cutBtn.title = elig.reason;
    const reasonEl = mkEl(doc, 'span', 'imp-wb-cloud-copy', elig.reason);
    reasonEl.dataset['part'] = 'cloud-cutover-reason';
    cutRow.append(cutBtn, reasonEl);
    card.append(cutRow);

    if (migration && (migration.steps?.length || isNum(migration.step))) {
      const ol = mkEl(doc, 'ol', 'imp-wb-cloud-list');
      ol.dataset['part'] = 'cloud-cutover-steps';
      const cur = migration.step ?? 0;
      const items: readonly MigrationStepView[] = migration.steps?.length
        ? migration.steps
        : CUTOVER_STEP_LABELS.map((name, i) => ({
            step: i + 1,
            name,
            status: i + 1 < cur ? 'done' : i + 1 === cur ? 'running' : 'pending',
          }));
      for (const st of items) {
        const li = mkEl(doc, 'li', 'imp-wb-cloud-sb');
        li.dataset['step'] = String(st.step);
        li.dataset['status'] = st.status;
        li.append(
          mkEl(doc, 'span', 'imp-wb-cloud-copy', st.name),
          mkBadge(doc, st.status, st.status === 'done' ? 'ok' : st.status === 'failed' ? 'danger' : st.status === 'running' ? 'info' : 'neutral'),
        );
        ol.append(li);
      }
      card.append(ol);
    }

    if (migration && isCutoverComplete(migration)) {
      const post = mkEl(doc, 'div', 'imp-wb-cloud-card imp-wb-cloud-card-sub');
      post.dataset['part'] = 'cloud-post-cutover';
      const rb = describeRollbackMode(migration);
      const safeTarget = sanitizeStrictHttpsUrl(migration.target_url ?? migration.target ?? resolveActiveTarget());
      const row = mkEl(doc, 'div', 'imp-wb-cloud-actions');
      if (safeTarget) {
        row.append(mkExtLink(doc, safeTarget, 'Open Cloud Workbench ->', 'imp-wb-cloud-cta', 'open-cloud-workbench'));
      }
      row.append(mkBtn(
        doc,
        busyOp === 'rollback' ? 'Rolling back\u2026' : 'Rollback to Previous Instance',
        'outline',
        'rollback-migration',
        () => { void handleRollback(); },
        sig,
        dis,
      ));
      const rbNote = mkEl(doc, 'p', 'imp-wb-cloud-copy', `Rollback mode: ${rb.label}`);
      rbNote.dataset['part'] = 'cloud-rollback-mode';
      post.append(row, rbNote);
      card.append(post);
    }

    if (mirrorNotice) card.append(mkCallout(doc, mirrorNotice.tone, mirrorNotice.text, 'cloud-mirror-notice'));
    return card;
  };

  const renderProvidersCard = (): HTMLElement => {
    const card = mkEl(doc, 'section', 'imp-wb-cloud-card');
    card.dataset['part'] = 'cloud-providers-card';
    const head = mkEl(doc, 'div', 'imp-wb-cloud-sb');
    head.append(
      mkEl(doc, 'h3', 'imp-wb-cloud-title', 'Provider Authentication & Paired Devices'),
      mkBtn(doc, 'Paired Devices', 'ghost', 'open-paired-devices', () => opts.onOpenSection?.('paired-devices'), sig),
    );
    const chips = mkEl(doc, 'div', 'imp-wb-cloud-row');
    const byId = new Map((opts.providerStatuses ?? []).map((s) => [s.id.toLowerCase(), s]));
    for (const tile of CLOUD_PROVIDER_TILES) {
      const st = byId.get(tile.id);
      const b = mkBtn(
        doc,
        st?.verified ? `${tile.label} \u00b7 Verified` : tile.label,
        'secondary',
        'open-provider-auth',
        () => opts.onOpenSection?.('providers'),
        sig,
      );
      b.dataset['provider'] = tile.id;
      chips.append(b);
    }
    card.append(head, chips);
    return card;
  };

  const render = (restoreAction?: string): void => {
    const activeEl = doc.activeElement as HTMLElement | null;
    const prevAction = restoreAction
      ?? (activeEl && typeof root.contains === 'function' && root.contains(activeEl) ? activeEl.dataset?.['action'] : undefined);
    const owner = isOwner();
    root.dataset['owner'] = String(owner);
    root.replaceChildren();

    if (migration?.read_only_fenced) {
      const rawUrl = migration.target_url ?? migration.target ?? resolveActiveTarget();
      const safeUrl = sanitizeStrictHttpsUrl(rawUrl);
      const label = redactCloudUri(rawUrl) || 'the target instance';
      const banner = mkCallout(
        doc,
        'warning',
        `This instance was migrated to ${label} and is read-only.`,
        'cloud-migrated-banner',
      );
      const row = mkEl(doc, 'div', 'imp-wb-cloud-actions');
      if (safeUrl) row.append(mkExtLink(doc, safeUrl, 'Open Active Instance ->', 'imp-wb-cloud-link', 'open-active-instance'));
      if (owner) row.append(mkBtn(doc, 'Roll Back Here', 'outline', 'rollback-here', () => { void handleRollback(); }, sig, Boolean(busyOp)));
      banner.append(row);
      root.append(banner);
    }

    root.append(renderHealthCard(owner));
    if (owner) {
      root.append(renderTargetCard(), renderMirrorCard(), renderProvidersCard());
    } else if (mirrorNotice) {
      root.append(mkCallout(doc, mirrorNotice.tone, mirrorNotice.text, 'cloud-mirror-notice'));
    }

    if (prevAction) {
      const nextEl = root.querySelector(`[data-action="${prevAction}"]`) as HTMLElement | null;
      nextEl?.focus?.();
    }
  };

  const runAction = async (action: CloudSettingsAction): Promise<void> => {
    if (sig.aborted) return;
    if (action === 'health') {
      if (isOwner()) await handleVerifyParity(); else await refresh();
      return;
    }
    if (action === 'parity') { await handleVerifyParity(); return; }
    if (action === 'connect') { targetInputEl?.focus?.(); return; }
    if (action === 'mirror') { await handleStartMirror(); return; }
    if (action === 'cutover') { await handleCutover(); return; }
    if (action === 'rollback') { await handleRollback(); }
  };

  const reset = (): void => {
    stopSse?.();
    stopSse = null;
    health = null;
    healthError = '';
    mirror = null;
    migration = null;
    lastPlan = null;
    pinnedTarget = null;
    probeReport = null;
    targetDraft = '';
    selectedTargetUri = '';
    targetNotice = null;
    mirrorNotice = null;
    transferSecrets = false;
    selectedSecretKeys.clear();
    selectedProviderLogins.clear();
    busyOp = '';
    render();
  };

  sig.addEventListener('abort', () => {
    stopSse?.();
    stopSse = null;
    toasts.clear();
    if (ownGate) gate.remove();
  }, { once: true });

  render();
  void refresh();

  return {
    refresh,
    runAction,
    applyEvent,
    getHealth: () => health,
    getMirrorStatus: () => mirror,
    getMigrationStatus: () => migration,
    isSecretTransferChecked: () => transferSecrets,
    reset,
  };
}
