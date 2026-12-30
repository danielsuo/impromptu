# Deploy Impromptu on GCP Always-Free

Deploy one `e2-micro` (1 GiB RAM, 30 GiB `pd-standard`) running Ubuntu 24.04 LTS
and tuned PostgreSQL 16 with zero SSH and zero Cloud NAT.

> Free for 1 always-on instance per eligible account; verify active free-tier
> eligibility in your cloud billing console. Outbound egress above 1 GB/month
> (North America, excluding China and Australia) is billed (~$0.08-$0.12/GB).

## Step 1: Select your project and launch

Confirm your active GCP project (must have a billing account attached):

```bash
gcloud config set project YOUR_PROJECT_ID
```

Run the idempotent launcher (defaults to `us-west1` and `local` PostgreSQL 16):

```bash
./launch.sh
```

-   **Mode A (recommended, 0 public ports):** Paste a one-off pre-authorized
    Tailscale auth key at the silent prompt (or pass `--tailscale-key-file`
    pointing to a `0600` file).
-   **Mode B (no extra account, ports 80/443 only):** Press Enter at the prompt
    to receive a single-use 15-minute HTTPS pairing link.
-   **Optional overrides:** Set `IMP_GCP_REGION` (`us-west1`, `us-central1`, or
    `us-east1`), `IMP_POSTGRES_MODE=external` (prompts silently for a TLS
    `DATABASE_URL` with `sslmode=require|verify-ca|verify-full`), and
    `--billing-account <ID> --budget-email <EMAIL>` for a `$1.00/mo` budget
    alert at 50%, 80%, and 100%.

## Step 2: Open your Workbench

Click the `https://` URL printed by `./launch.sh` and authenticate your model
providers directly in the browser. In Mode B, the pairing guest attribute is
cleared immediately after printing (with a 15-minute on-VM self-delete
backstop).

To tear down later:

```bash
./launch.sh --destroy --no-retain-storage
```
