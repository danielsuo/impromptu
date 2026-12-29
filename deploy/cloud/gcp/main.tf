terraform {
  required_version = ">= 1.9.0"

  required_providers {
    google = {
      source  = "hashicorp/google"
      version = "~> 6.0"
    }
  }
}

provider "google" {
  project = var.project_id
  region  = var.region
  zone    = local.effective_zone
}

locals {
  manifest                = jsondecode(file("${path.module}/../manifest.json"))
  effective_zone          = var.zone != "" ? var.zone : "${var.region}-b"
  effective_release_tag   = var.release_tag != "" ? var.release_tag : local.manifest.release_tag
  effective_bundle_sha256 = var.cloud_bundle_sha256 != "" ? var.cloud_bundle_sha256 : local.manifest.artifacts.cloud_init_bundle_sha256
  connect_mode            = nonsensitive(var.tailscale_auth_key != "") ? "tailscale" : "pairing"
  disk_class              = var.boot_disk_type == "pd-standard" ? "hdd" : "ssd"
  enable_budget           = var.billing_account_id != "" && var.budget_alert_email != ""
  db_url_b64              = var.postgres_mode == "external" ? base64encode(var.database_url) : ""

  stage0_00 = file("${path.module}/../cloud-init-stage0.yaml.tmpl")
  stage0_01 = replace(local.stage0_00, "{{IMP_CLOUD_PROVIDER}}", "gcp")
  stage0_02 = replace(local.stage0_01, "{{IMP_CONNECT_MODE}}", local.connect_mode)
  stage0_03 = replace(local.stage0_02, "{{IMP_POSTGRES_MODE}}", var.postgres_mode)
  stage0_04 = replace(local.stage0_03, "{{IMP_EGRESS_CAP_MB}}", "1024")
  stage0_05 = replace(local.stage0_04, "{{IMP_EGRESS_CONSERVE}}", "true")
  stage0_06 = replace(local.stage0_05, "{{IMP_FREE_TIER_EXPIRES_MONTHS}}", "0")
  stage0_07 = replace(local.stage0_06, "{{IMP_RELEASE_TAG}}", local.effective_release_tag)
  stage0_08 = replace(local.stage0_07, "{{IMP_RELEASE_BASE_URL}}", local.manifest.release_base_url)
  stage0_09 = replace(local.stage0_08, "{{IMP_CLOUD_BUNDLE_SHA256}}", local.effective_bundle_sha256)
  stage0_10 = replace(local.stage0_09, "{{IMP_TS_HOSTNAME}}", var.tailscale_hostname)
  stage0_11 = replace(local.stage0_10, "{{IMP_DB_HOST}}", "")
  stage0_12 = replace(local.stage0_11, "{{IMP_DB_PORT}}", "5432")
  stage0_13 = replace(local.stage0_12, "{{IMP_DB_NAME}}", "impromptu")
  stage0_14 = replace(local.stage0_13, "{{IMP_DB_USER}}", "impromptu")
  stage0_15 = replace(local.stage0_14, "{{IMP_DISK_CLASS}}", local.disk_class)
  stage0_16 = replace(local.stage0_15, "{{IMP_ADMIN_SSH_KEY_PROVIDED}}", "false")
  stage0_17 = replace(local.stage0_16, "{{IMP_TS_AUTH_KEY_B64}}", base64encode(var.tailscale_auth_key))
  stage0_18 = replace(local.stage0_17, "{{IMP_DB_PASSWORD_B64}}", "")
  stage0_19 = replace(local.stage0_18, "{{IMP_DATABASE_URL_B64}}", local.db_url_b64)
  stage0_20 = replace(local.stage0_19, "{{IMP_CFN_SIGNAL_URL_B64}}", "")
  stage0_21 = replace(local.stage0_20, "{{IMP_PUBLIC_DOMAIN_B64}}", base64encode(var.domain_name))
  user_data = replace(local.stage0_21, "{{IMP_TS_OWNER_LOGIN_B64}}", base64encode(var.tailscale_owner_login))
}

# Dedicated VPC avoids inheriting default-allow-ssh (0.0.0.0/0 tcp:22) and
# incurs zero cost. No Cloud NAT gateway or static external IP is created.
resource "google_compute_network" "imp" {
  name                    = "${var.instance_name}-vpc"
  auto_create_subnetworks = false
}

resource "google_compute_subnetwork" "imp" {
  name          = "${var.instance_name}-subnet"
  ip_cidr_range = "10.42.0.0/24"
  region        = var.region
  network       = google_compute_network.imp.id
}

# Mode A (tailscale): 0 inbound firewall rules.
# Mode B (pairing): strictly tcp:80,443 targeting tag imp-cloud (0 tcp:22).
resource "google_compute_firewall" "imp_pairing_ingress" {
  count = local.connect_mode == "pairing" ? 1 : 0

  name          = "${var.instance_name}-allow-http-https"
  network       = google_compute_network.imp.name
  direction     = "INGRESS"
  source_ranges = ["0.0.0.0/0"]
  target_tags   = ["imp-cloud"]

  allow {
    protocol = "tcp"
    ports    = ["80", "443"]
  }
}

resource "google_service_account" "imp" {
  account_id   = "imp-${substr(var.instance_name, 0, 22)}-vm"
  display_name = "Impromptu minimal VM service account (zero OAuth scopes)"
}

resource "google_compute_instance" "imp" {
  name         = var.instance_name
  machine_type = var.machine_type
  zone         = local.effective_zone
  tags         = ["imp-cloud"]

  boot_disk {
    auto_delete = !var.retain_storage_on_delete

    initialize_params {
      image = var.boot_image
      type  = var.boot_disk_type
      size  = var.boot_disk_size_gb
    }
  }

  network_interface {
    subnetwork = google_compute_subnetwork.imp.id

    access_config {
      network_tier = var.network_tier
    }
  }

  shielded_instance_config {
    enable_secure_boot          = true
    enable_vtpm                 = true
    enable_integrity_monitoring = true
  }

  service_account {
    email  = google_service_account.imp.email
    scopes = []
  }

  metadata = {
    enable-oslogin          = "TRUE"
    block-project-ssh-keys  = "TRUE"
    enable-guest-attributes = "TRUE"
    user-data               = local.user_data
  }

  lifecycle {
    ignore_changes = [
      metadata["enable-guest-attributes"],
      metadata["impromptu-pairing-ack"],
    ]
  }
}

data "google_project" "current" {
  count      = local.enable_budget ? 1 : 0
  project_id = var.project_id
}

resource "google_monitoring_notification_channel" "budget_email" {
  count        = local.enable_budget ? 1 : 0
  display_name = "${var.instance_name} $1/mo budget alert"
  type         = "email"

  labels = {
    email_address = var.budget_alert_email
  }
}

resource "google_billing_budget" "imp_monthly" {
  count           = local.enable_budget ? 1 : 0
  billing_account = var.billing_account_id
  display_name    = "${var.instance_name}-free-tier-1usd"

  budget_filter {
    projects = ["projects/${data.google_project.current[0].number}"]
  }

  amount {
    specified_amount {
      currency_code = "USD"
      units         = "1"
    }
  }

  threshold_rules {
    threshold_percent = 0.5
    spend_basis       = "CURRENT_SPEND"
  }

  threshold_rules {
    threshold_percent = 0.8
    spend_basis       = "CURRENT_SPEND"
  }

  threshold_rules {
    threshold_percent = 1.0
    spend_basis       = "CURRENT_SPEND"
  }

  all_updates_rule {
    monitoring_notification_channels = [
      google_monitoring_notification_channel.budget_email[0].id,
    ]
  }
}
