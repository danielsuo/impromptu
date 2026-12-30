variable "project_id" {
  description = "GCP project ID hosting the Impromptu Always-Free VM."
  type        = string

  validation {
    condition     = length(trimspace(var.project_id)) > 0
    error_message = "project_id must be non-empty."
  }
}

variable "instance_name" {
  description = "Compute Engine instance and resource name prefix."
  type        = string
  default     = "impromptu"

  validation {
    condition     = can(regex("^[a-z]([a-z0-9-]{0,28}[a-z0-9])?$", var.instance_name))
    error_message = "instance_name must be 1-30 lowercase letters, digits, or internal hyphens starting with a letter."
  }
}

variable "region" {
  description = "GCP region. Always-Free e2-micro requires us-west1, us-central1, or us-east1."
  type        = string
  default     = "us-west1"

  validation {
    condition     = var.allow_paid_sku || contains(["us-west1", "us-central1", "us-east1"], var.region)
    error_message = "region must be one of us-west1, us-central1, or us-east1 for GCP Always-Free (set allow_paid_sku = true to override)."
  }
}

variable "zone" {
  description = "GCP zone inside region. Defaults to <region>-b (e.g. us-west1-b) when empty."
  type        = string
  default     = ""

  validation {
    condition     = var.zone == "" || startswith(var.zone, "${var.region}-")
    error_message = "zone must be empty or belong to var.region."
  }
}

variable "machine_type" {
  description = "Compute Engine machine type. Always-Free requires e2-micro (1 GiB RAM)."
  type        = string
  default     = "e2-micro"

  validation {
    condition     = var.allow_paid_sku || var.machine_type == "e2-micro"
    error_message = "machine_type must be e2-micro for GCP Always-Free (set allow_paid_sku = true to override)."
  }
}

variable "boot_disk_type" {
  description = "Persistent boot disk type. Always-Free requires pd-standard (pd-balanced and pd-ssd are billed)."
  type        = string
  default     = "pd-standard"

  validation {
    condition     = var.allow_paid_sku || var.boot_disk_type == "pd-standard"
    error_message = "boot_disk_type must be pd-standard for GCP Always-Free; pd-balanced and pd-ssd are billed (set allow_paid_sku = true to override)."
  }
}

variable "boot_disk_size_gb" {
  description = "Persistent boot disk size in GiB. Always-Free covers up to 30 GB-months of pd-standard."
  type        = number
  default     = 30

  validation {
    condition     = var.boot_disk_size_gb >= 10 && (var.allow_paid_sku || var.boot_disk_size_gb <= 30)
    error_message = "boot_disk_size_gb must be between 10 and 30 for GCP Always-Free (set allow_paid_sku = true to override)."
  }
}

variable "boot_image" {
  description = "Rolling official Ubuntu 24.04 LTS amd64 image family."
  type        = string
  default     = "projects/ubuntu-os-cloud/global/images/family/ubuntu-2404-lts-amd64"
}

variable "network_tier" {
  description = "Network service tier for the single ephemeral external IPv4 (STANDARD default; PREMIUM carries higher egress rates)."
  type        = string
  default     = "STANDARD"

  validation {
    condition     = contains(["STANDARD", "PREMIUM"], var.network_tier)
    error_message = "network_tier must be STANDARD or PREMIUM."
  }
}

variable "allow_paid_sku" {
  description = "Explicit opt-in permitting non-Always-Free region, machine_type, or boot disk settings."
  type        = bool
  default     = false
}

variable "retain_storage_on_delete" {
  description = "When true, disables boot disk auto_delete so /var/lib/impromptu survives VM deletion."
  type        = bool
  default     = true
}

variable "postgres_mode" {
  description = "PostgreSQL 16 mode: local (tuned PG 16 on VM) or external (user-supplied TLS DATABASE_URL). GCP has no Always-Free Cloud SQL tier."
  type        = string
  default     = "local"

  validation {
    condition     = contains(["local", "external"], var.postgres_mode)
    error_message = "postgres_mode must be local or external."
  }
}

variable "database_url" {
  description = "External PostgreSQL URL (required only when postgres_mode is external). Pass via TF_VAR_database_url or launch.sh, never argv."
  type        = string
  default     = ""
  sensitive   = true

  validation {
    condition = var.postgres_mode != "external" || (
      can(regex("^postgres(ql)?://[^[:space:]]+$", var.database_url)) &&
      can(regex("([?&])sslmode=(require|verify-ca|verify-full)(&|$)", var.database_url))
    )
    error_message = "When postgres_mode is external, database_url must be a postgres:// or postgresql:// URL with sslmode=require, verify-ca, or verify-full."
  }
}

variable "tailscale_auth_key" {
  description = "Optional one-off Tailscale auth key. Non-empty selects Mode A (0 inbound ports); empty selects Mode B (Auto-TLS + pairing link)."
  type        = string
  default     = ""
  sensitive   = true
}

variable "tailscale_hostname" {
  description = "Tailscale MagicDNS hostname label for Mode A."
  type        = string
  default     = "imp"

  validation {
    condition     = can(regex("^[a-z0-9]([a-z0-9-]{0,30}[a-z0-9])?$", var.tailscale_hostname))
    error_message = "tailscale_hostname must be 1-32 lowercase ASCII letters, digits, or internal hyphens."
  }
}

variable "tailscale_owner_login" {
  description = "Optional exact tailnet login pin for shared/org tailnets."
  type        = string
  default     = ""
}

variable "domain_name" {
  description = "Optional custom domain for Mode B Auto-TLS."
  type        = string
  default     = ""
}

variable "billing_account_id" {
  description = "Optional GCP billing account ID (XXXXXX-XXXXXX-XXXXXX) for a $1.00/mo budget alert (requires budget_alert_email)."
  type        = string
  default     = ""
}

variable "budget_alert_email" {
  description = "Optional email address for a $1.00/mo GCP billing budget alert at 50%, 80%, and 100% (requires billing_account_id)."
  type        = string
  default     = ""
}

variable "release_tag" {
  description = "Optional Impromptu release semver tag override (vX.Y.Z[-prerelease]). Defaults to manifest.json release_tag when empty."
  type        = string
  default     = ""

  validation {
    condition     = var.release_tag == "" || can(regex("^v(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)(-[0-9A-Za-z-]+(\\.[0-9A-Za-z-]+)*)?$", var.release_tag))
    error_message = "release_tag must be empty or a valid semver tag (vX.Y.Z[-prerelease])."
  }
}

variable "cloud_bundle_sha256" {
  description = "Optional SHA-256 hex digest override for cloud-init.bundle.json. Defaults to manifest.json artifacts.cloud_init_bundle_sha256 when empty."
  type        = string
  default     = ""

  validation {
    condition     = var.cloud_bundle_sha256 == "" || can(regex("^[0-9a-f]{64}$", var.cloud_bundle_sha256))
    error_message = "cloud_bundle_sha256 must be empty or a 64-character lowercase hex SHA-256 digest."
  }
}
