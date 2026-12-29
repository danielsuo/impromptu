output "instance_name" {
  description = "Provisioned Compute Engine VM name."
  value       = google_compute_instance.imp.name
}

output "zone" {
  description = "Compute Engine zone hosting the VM."
  value       = local.effective_zone
}

output "connect_mode" {
  description = "Active zero-SSH connection mode (tailscale or pairing)."
  value       = local.connect_mode
}

output "postgres_mode" {
  description = "Active PostgreSQL 16 mode (local or external)."
  value       = var.postgres_mode
}

output "workbench_url_hint" {
  description = "Expected HTTPS URL (launch.sh reads the exact MagicDNS or one-time pairing URL from guest attributes)."
  value = (
    local.connect_mode == "tailscale"
    ? "https://${var.tailscale_hostname}.<tailnet>.ts.net"
    : (
      var.domain_name != ""
      ? "https://${var.domain_name}"
      : "https://${replace(google_compute_instance.imp.network_interface[0].access_config[0].nat_ip, ".", "-")}.sslip.io"
    )
  )
}

output "egress_budget" {
  description = "GCP Always-Free monthly outbound egress budget enforced by impromptu-health.timer."
  value = {
    cap_mib          = 1024
    warning_mib      = 750
    conserve_mib     = 900
    conserve_enabled = true
    billing_timezone = "America/Los_Angeles"
  }
}

output "free_tier_notice" {
  description = "Free-tier eligibility and clean teardown hint."
  value       = "Free for 1 always-on e2-micro (30 GiB pd-standard, 1 GB/mo North America egress excl. China/Australia) per eligible account; verify in GCP Billing. Teardown: terraform destroy (set retain_storage_on_delete=false to also delete the boot disk)."
}
