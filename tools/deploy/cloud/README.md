# Script-Based Free-Tier Cloud Deployment

Declarative, zero-SSH templates and idempotent CLI scripts for deploying
Impromptu (`imp`) with PostgreSQL 16 onto the **AWS**, **GCP**, and **Azure**
free tiers (see `specs/cloud.md`). Every script resolves and Ed25519-verifies
the latest signed GitHub release (`SHA256SUMS` + `SHA256SUMS.sig`) and deploys
directly into your own cloud account via your local cloud CLI — with zero
Impromptu-operated relay, zero S3 template mirror, zero browser console
redirects, zero on-box compilation, and zero hidden-bill resources.

> **Eligibility notice:** Free for 1 always-on instance per eligible account;
> verify active free-tier eligibility in your cloud billing console. Running two
> `t3.micro` or `Standard_B1s` VMs concurrently exhausts `750 hours/month` in
> roughly 15 days; running a second GCP `e2-micro` bills standard rates.

## Deploy Scripts & Free-Tier Matrix

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Cloud | Compute & Disk | PostgreSQL 16 | Duration & Post-Expiry Estimate | Deploy Script & Required CLI |
|---|---|---|---|---|
| **AWS** | `t3.micro` (or `t2.micro`, `t4g.micro`), `CPUCredits: standard`, 30 GiB encrypted `gp3` EBS | `local` (default) or private `rds` (`db.t4g.micro` / `db.t3.micro`, 20 GiB, no autoscale) | **12 months** classic Free Tier (or up to 6-mo promotional credit on Free Plan). ~$10-13/mo after month 12 (+~$14-16/mo with RDS). | `./tools/deploy/cloud/aws/launch.sh` (`aws` CLI v2; `cloudformation deploy --template-file`, `<= 51,200` B, no S3) |
| **GCP** | `e2-micro`, 30 GiB `pd-standard` in `us-west1`, `us-central1`, or `us-east1` | `local` (default) or `external` TLS `DATABASE_URL` (no Always-Free Cloud SQL) | **Always Free** (billing account required). **1 GB/mo** North America egress excl. China/Australia; excess ~$0.08-$0.12/GB. | `./tools/deploy/cloud/gcp/launch.sh` (`gcloud` + `terraform >= 1.9.0`) |
| **Azure** | `Standard_B1s` (or regional `Standard_B2ats_v2` / `Standard_B2pts_v2`), 64 GiB tier `P6` `Premium_LRS` SSD | `local` (default) or `flexible` (`Standard_B1ms`, 32 GiB, `autoGrow: Disabled`) | **12 months** from Free Account signup (15 GB/mo egress). ~$9-12/mo after month 12 (+~$13-16/mo with Flexible Server; `private-vnet` adds ~$0.50/mo DNS zone). | `./tools/deploy/cloud/azure/launch.sh` (`az` CLI; `az deployment group create --template-file`) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Run without cloning via the unified entrypoint (add `--dry-run` to verify the
signed release and inputs without creating or mutating cloud resources):

```bash
curl -fsSL https://raw.githubusercontent.com/danielsuo/impromptu/main/tools/deploy/cloud/launch.sh \
  | bash -s -- --provider aws --region us-east-1 --postgres-mode local --instance-type t3.micro --connect-mode tailscale

curl -fsSL https://raw.githubusercontent.com/danielsuo/impromptu/main/tools/deploy/cloud/launch.sh \
  | bash -s -- --provider gcp --region us-west1 --postgres-mode local --connect-mode tailscale

curl -fsSL https://raw.githubusercontent.com/danielsuo/impromptu/main/tools/deploy/cloud/launch.sh \
  | bash -s -- --provider azure --region eastus --postgres-mode local --instance-type Standard_B1s --connect-mode tailscale
```

Never place secrets (`TAILSCALE_AUTH_KEY`, `IMP_DB_PASSWORD`, or `DATABASE_URL`)
in CLI `argv` (all scripts reject secret flags with exit code `2`). Supply them
via a `0600`/`0400` file (`--tailscale-key-file`, `--db-password-file`,
`--database-url-file`), environment variable, or silent `/dev/tty` prompt. For
AWS `rds` and Azure `flexible`, an omitted initial DB password is generated with
a 32-char CSPRNG and rotated on first boot.

## Zero-SSH Connection Modes

-   **Mode A — Tailscale (recommended, 0 public ports):** Supply a one-off
    pre-authorized Tailscale auth key. The VM joins via `--auth-key=file:` from
    `tmpfs`, shreds the key immediately, blocks Funnel, and exposes
    `tailscale serve --bg --https=443 unix:/var/lib/impromptu/run/tailscale-ui.sock`
    (`SO_PEERCRED`-verified) with zero inbound firewall rules. Set
    `TailscaleOwnerLogin` on shared or organization tailnets.
-   **Mode B — Auto-TLS + one-time pairing (ports 80/443 only):** Leave the
    Tailscale auth key empty. Caddy 2 terminates TLS 1.2/1.3 (custom domain,
    else ACME `shortlived` IP certificate, else `<a-b-c-d>.sslip.io`; zero
    plain-HTTP fallback) with query-stripped access logs and mints a single-use
    15-minute 256-bit pairing link (`https://<host>/?pair=<token>`).
    -   **AWS:** Printed in the `WorkbenchUrl` stack output via
        `WaitConditionHandle`.
    -   **GCP:** Printed once by `./launch.sh` from guest attribute
        `impromptu/pairing_url`, then immediately cleared (15-minute on-VM
        self-delete backstop).
    -   **Azure:** Polled, printed once, and shredded from `tmpfs` by
        `azure/launch.sh` via `az vm run-command invoke` (never persisted in ARM
        deployment history).

If a Mode B pairing link expires or locks out after 5 failed attempts,
regenerate it locally via your cloud console's IAM run-command:

```bash
sudo -u imp /var/lib/impromptu/slots/current/bin/imp pair --regenerate \
  --cloud-bootstrap --config /var/lib/impromptu/config/config.toml
```

## Shared 1 GiB Hardening & Cost Guardrails

-   **Memory & OOM:** `256 MiB` `zstd` `zram0` (priority `100`) + `2 GiB` `0600`
    `/var/swap/impromptu.swap` (priority `10`) configured before package
    install; `postgresql-1gib.conf` (`shared_buffers=128MB`, `work_mem=4MB`,
    `maintenance_work_mem=32MB`, `max_connections=20`, SCRAM-SHA-256 on
    `127.0.0.1` only); OOM scores `postgresql=-500`, `impromptu=-200`,
    `tailscaled`/`caddy=-100`, `agent=0`, transient CLI children `+300`.
-   **Signed pre-built bootstrap:** All three templates share the compact
    `cloud-init-stage0.yaml.tmpl` stub (keeping AWS raw `UserData <= 14 KiB`).
    It verifies Ed25519 `SHA256SUMS.sig` against
    `/etc/impromptu/release-signing-key.pub` and the pinned
    `cloud-init.bundle.json` SHA-256 over TLS 1.2+ before unpacking, then
    `impromptu-install-release.sh` verifies, audits, and unpacks
    `imp-<tag>-<triple>.tar.gz` (`--strip-components=1`) into
    `/var/lib/impromptu/slots/<tag>/`.
-   **IMDS & WireServer firewall:** `impromptu-imds-guard.service` loads an
    isolated `nftables` table (`inet impromptu_imds_guard`) that accepts
    strictly `systemd-resolve` to `169.254.169.254:53` and `168.63.129.16:53`
    (UDP/TCP) and `systemd-timesync`/`_chrony` to `169.254.169.254:123` (UDP),
    then drops all other non-root (`skuid != 0`) traffic to
    `169.254.169.254/32`, `169.254.170.2/32`, `fd00:ec2::254/128`, and
    `168.63.129.16/32`.
-   **Zero surprise-bill resources:** No NAT Gateways, Bastion hosts, Load
    Balancers, DB storage autoscaling, Multi-AZ standbys, geo-redundant backups,
    paid secret-manager secrets, custom KMS keys, or secondary public IPv4s.
-   **`$1.00/mo` budget alerts:** Set `BudgetAlertEmail` (AWS/Azure: 80% actual,
    100% forecasted) or `--billing-account` + `--budget-email` (GCP: 50%, 80%,
    100% current spend). On GCP, `impromptu-health.timer` also meters monthly
    `tx_bytes` in `America/Los_Angeles` (`warning` at `750 MiB`, `conserve` at
    `900 MiB` of `1,024 MiB`).

## Clean Teardown

-   **AWS:** Run `./tools/deploy/cloud/aws/launch.sh --destroy` (add
    `--no-retain-storage` to also delete the 30 GiB root EBS volume and skip the
    final RDS snapshot).
-   **GCP:** Run `./tools/deploy/cloud/gcp/launch.sh --destroy` (add
    `--no-retain-storage` to also delete the boot disk). In standalone piped
    mode, `terraform.tfstate` persists at mode `0600` under
    `${XDG_STATE_HOME:-$HOME/.local/state}/impromptu/cloud/gcp/<project>-<name>/`.
-   **Azure:** Run `./tools/deploy/cloud/azure/launch.sh --destroy` (deletes the
    Azure resource group; pass `--no-retain-storage` when deploying to set
    `osDiskDeleteOption=Delete` if deleting only the VM).

## Maintainer: Release Signing & Template Rendering

`release-signing-key.pub` holds the pinned RFC 8410 Ed25519 SPKI public key
(44-byte DER, OID `1.3.101.112`). To rotate it (coordinating with an idle
`release.yml` window so secret and public key stay matched):

```bash
umask 077
openssl genpkey -algorithm ED25519 -out /tmp/imp-release.key
openssl pkey -in /tmp/imp-release.key -pubout -out tools/deploy/cloud/release-signing-key.pub
gh secret set IMP_RELEASE_ED25519_PRIVATE_KEY -R danielsuo/impromptu < /tmp/imp-release.key
shred -u /tmp/imp-release.key
python3 tools/deploy/cloud/render.py
```

`.github/workflows/release.yml` fails closed unless
`IMP_RELEASE_ED25519_PRIVATE_KEY` matches `tools/deploy/cloud/release-signing-key.pub`
and publishes `SHA256SUMS`, `SHA256SUMS.sig` (64-byte raw Ed25519),
`release-signing-key.pub`, `manifest.json`, `cloudformation.yaml`,
`azuredeploy.json`, and `cloud-init.bundle.json` directly as GitHub release
assets (no S3 mirror).

Re-render and verify locally:

```bash
python3 tools/deploy/cloud/render.py --check
python3 -m unittest tools/deploy/cloud/cloud_templates_test.py
```
