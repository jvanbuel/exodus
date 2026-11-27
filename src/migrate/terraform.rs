//! Map Terraform resources from AWS / GCP / Azure to an EU cloud provider.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::LazyLock;

use anyhow::{bail, Result};
use regex::Regex;

use super::{out_dir, walk_text, Automation, Change, Context, Outcome};

pub static TERRAFORM: Automation = Automation {
    id: "terraform-scaffold",
    title: "Map Terraform resources to an EU cloud",
    description: "Inventories AWS/GCP/Azure resources in your Terraform code and generates a provider config, resource scaffold and mapping report for the target cloud.",
    params: &[],
    needs_vendor: true,
    plan: plan_terraform,
};

/// A `resource` block found in Terraform code.
#[derive(Debug, Clone)]
pub struct TfResource {
    pub kind: String,
    pub name: String,
    pub file: String,
    pub line: usize,
    /// Simple top-level string attributes.
    pub attrs: BTreeMap<String, String>,
}

/// All resource blocks under root.
pub fn parse_terraform(root: &std::path::Path) -> Vec<TfResource> {
    static BLOCK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?m)^resource\s+"([a-z0-9_]+)"\s+"([A-Za-z0-9_-]+)"\s*\{"#).unwrap()
    });
    static ATTR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?m)^\s{2}([a-z_]+)\s*=\s*"([^"$]*)"\s*$"#).unwrap());
    let mut out = vec![];
    walk_text(root, Some(&["tf"]), &mut |rel, data| {
        let blocks: Vec<_> = BLOCK.captures_iter(&data).collect();
        for (i, c) in blocks.iter().enumerate() {
            let whole = c.get(0).unwrap();
            let end = blocks
                .get(i + 1)
                .map(|n| n.get(0).unwrap().start())
                .unwrap_or(data.len());
            let mut attrs = BTreeMap::new();
            for a in ATTR.captures_iter(&data[whole.end()..end]) {
                attrs
                    .entry(a[1].to_string())
                    .or_insert_with(|| a[2].to_string());
            }
            out.push(TfResource {
                kind: c[1].to_string(),
                name: c[2].to_string(),
                file: rel.to_string(),
                line: data[..whole.start()].matches('\n').count() + 1,
                attrs,
            });
        }
    });
    out
}

/// Column order of the mapping table.
const TARGETS: [&str; 7] = [
    "scaleway", "ovhcloud", "hetzner", "stackit", "ionos", "exoscale", "upcloud",
];

struct Concept {
    name: &'static str,
    sources: &'static [&'static str],
    targets: [&'static str; 7],
    hint: &'static str,
}

#[rustfmt::skip]
static CONCEPTS: &[Concept] = &[
    Concept { name: "virtual machine",
        sources: &["aws_instance", "aws_launch_template", "google_compute_instance", "google_compute_instance_template", "azurerm_linux_virtual_machine", "azurerm_windows_virtual_machine", "azurerm_virtual_machine"],
        targets: ["scaleway_instance_server", "ovh_cloud_project_instance", "hcloud_server", "stackit_server", "ionoscloud_server", "exoscale_compute_instance", "upcloud_server"], hint: "" },
    Concept { name: "autoscaling group",
        sources: &["aws_autoscaling_group", "google_compute_instance_group_manager", "azurerm_linux_virtual_machine_scale_set"],
        targets: ["scaleway_autoscaling_instance_group", "", "", "", "", "exoscale_instance_pool", ""], hint: "consider running the workload on managed Kubernetes" },
    Concept { name: "object storage bucket",
        sources: &["aws_s3_bucket", "google_storage_bucket", "azurerm_storage_container", "azurerm_storage_account"],
        targets: ["scaleway_object_bucket", "ovh_cloud_project_storage", "", "stackit_objectstorage_bucket", "ionoscloud_s3_bucket", "", "upcloud_managed_object_storage"],
        hint: "S3-compatible: the aws provider with a custom endpoint also works; copy data with `exodus migrate rclone-s3`" },
    Concept { name: "bucket configuration", sources: &["aws_s3_bucket_*"],
        targets: ["scaleway_object_bucket_*", "", "", "", "ionoscloud_s3_bucket_*", "", ""], hint: "versioning, lifecycle, CORS and policies are configured per provider" },
    Concept { name: "kubernetes cluster", sources: &["aws_eks_cluster", "google_container_cluster", "azurerm_kubernetes_cluster"],
        targets: ["scaleway_k8s_cluster", "ovh_cloud_project_kube", "", "stackit_ske_cluster", "ionoscloud_k8s_cluster", "exoscale_sks_cluster", "upcloud_kubernetes_cluster"],
        hint: "Hetzner has no managed Kubernetes: use the kube-hetzner module or hetzner-k3s" },
    Concept { name: "kubernetes node pool", sources: &["aws_eks_node_group", "google_container_node_pool", "azurerm_kubernetes_cluster_node_pool"],
        targets: ["scaleway_k8s_pool", "ovh_cloud_project_kube_nodepool", "", "stackit_ske_cluster (node_pools block)", "ionoscloud_k8s_node_pool", "exoscale_sks_nodepool", "upcloud_kubernetes_node_group"], hint: "" },
    Concept { name: "managed SQL database",
        sources: &["aws_db_instance", "aws_rds_cluster", "aws_rds_cluster_instance", "google_sql_database_instance", "azurerm_postgresql_flexible_server", "azurerm_postgresql_server", "azurerm_mysql_flexible_server", "azurerm_mssql_server"],
        targets: ["scaleway_rdb_instance", "ovh_cloud_project_database", "", "stackit_postgresflex_instance", "ionoscloud_pg_cluster", "exoscale_dbaas", "upcloud_managed_database_postgresql"],
        hint: "migrate data with pg_dump/pg_restore or logical replication" },
    Concept { name: "cache (Redis/Valkey)", sources: &["aws_elasticache_cluster", "aws_elasticache_replication_group", "google_redis_instance", "azurerm_redis_cache"],
        targets: ["scaleway_redis_cluster", "ovh_cloud_project_database", "", "stackit_redis_instance", "", "exoscale_dbaas", ""], hint: "" },
    Concept { name: "private network", sources: &["aws_vpc", "google_compute_network", "azurerm_virtual_network"],
        targets: ["scaleway_vpc", "ovh_cloud_project_network_private", "hcloud_network", "stackit_network", "ionoscloud_lan", "exoscale_private_network", "upcloud_network"], hint: "" },
    Concept { name: "subnet", sources: &["aws_subnet", "google_compute_subnetwork", "azurerm_subnet"],
        targets: ["scaleway_vpc_private_network", "ovh_cloud_project_network_private_subnet", "hcloud_network_subnet", "", "", "", ""], hint: "" },
    Concept { name: "firewall / security group",
        sources: &["aws_security_group", "aws_security_group_rule", "aws_vpc_security_group_*", "google_compute_firewall", "azurerm_network_security_group", "azurerm_network_security_rule"],
        targets: ["scaleway_instance_security_group", "openstack_networking_secgroup_v2", "hcloud_firewall", "stackit_security_group", "ionoscloud_firewall", "exoscale_security_group", "upcloud_firewall_rules"], hint: "" },
    Concept { name: "load balancer",
        sources: &["aws_lb", "aws_alb", "aws_elb", "aws_lb_listener", "aws_lb_target_group", "google_compute_forwarding_rule", "google_compute_backend_service", "azurerm_lb", "azurerm_application_gateway"],
        targets: ["scaleway_lb", "ovh_cloud_project_loadbalancer", "hcloud_load_balancer", "stackit_loadbalancer", "ionoscloud_networkloadbalancer", "exoscale_nlb", "upcloud_loadbalancer"], hint: "" },
    Concept { name: "public IP", sources: &["aws_eip", "google_compute_address", "google_compute_global_address", "azurerm_public_ip"],
        targets: ["scaleway_instance_ip", "", "hcloud_primary_ip", "stackit_public_ip", "ionoscloud_ipblock", "exoscale_elastic_ip", "upcloud_floating_ip_address"], hint: "" },
    Concept { name: "block volume", sources: &["aws_ebs_volume", "aws_volume_attachment", "google_compute_disk", "azurerm_managed_disk"],
        targets: ["scaleway_block_volume", "openstack_blockstorage_volume_v3", "hcloud_volume", "stackit_volume", "ionoscloud_volume", "exoscale_block_storage_volume", "upcloud_storage"], hint: "" },
    Concept { name: "SSH key", sources: &["aws_key_pair", "google_os_login_ssh_public_key", "azurerm_ssh_public_key"],
        targets: ["scaleway_iam_ssh_key", "openstack_compute_keypair_v2", "hcloud_ssh_key", "stackit_key_pair", "", "exoscale_ssh_key", ""], hint: "" },
    Concept { name: "DNS zone", sources: &["aws_route53_zone", "google_dns_managed_zone", "azurerm_dns_zone"],
        targets: ["scaleway_domain_zone", "ovh_domain_zone", "hetznerdns_zone", "stackit_dns_zone", "ionoscloud_dns_zone", "exoscale_domain", ""], hint: "or move DNS to deSEC / bunny.net" },
    Concept { name: "DNS record", sources: &["aws_route53_record", "google_dns_record_set", "azurerm_dns_*_record"],
        targets: ["scaleway_domain_record", "ovh_domain_zone_record", "hetznerdns_record", "stackit_dns_record_set", "ionoscloud_dns_record", "exoscale_domain_record", ""], hint: "" },
    Concept { name: "container registry", sources: &["aws_ecr_repository", "google_artifact_registry_repository", "google_container_registry", "azurerm_container_registry"],
        targets: ["scaleway_registry_namespace", "ovh_cloud_project_containerregistry", "", "", "ionoscloud_container_registry", "", ""], hint: "or use your forge's package registry (Codeberg/Forgejo)" },
    Concept { name: "serverless function", sources: &["aws_lambda_function", "google_cloudfunctions_function", "google_cloudfunctions2_function", "azurerm_function_app", "azurerm_linux_function_app"],
        targets: ["scaleway_function", "", "", "", "", "", ""], hint: "or package as a container and run on serverless containers / Kubernetes" },
    Concept { name: "serverless container", sources: &["google_cloud_run_service", "google_cloud_run_v2_service", "aws_apprunner_service", "aws_ecs_service", "aws_ecs_task_definition", "azurerm_container_app"],
        targets: ["scaleway_container", "", "", "", "", "", ""], hint: "Clever Cloud, Scalingo and Koyeb also run containers" },
    Concept { name: "secret", sources: &["aws_secretsmanager_secret", "aws_secretsmanager_secret_version", "aws_ssm_parameter", "google_secret_manager_secret", "azurerm_key_vault_secret"],
        targets: ["scaleway_secret", "", "", "stackit_secretsmanager_instance", "", "", ""], hint: "or run OpenBao / Vault on your new cloud" },
    Concept { name: "KMS key", sources: &["aws_kms_key", "google_kms_crypto_key", "azurerm_key_vault_key"],
        targets: ["scaleway_key_manager_key", "", "", "", "", "", ""], hint: "" },
    Concept { name: "message queue", sources: &["aws_sqs_queue", "aws_sns_topic", "google_pubsub_topic", "google_pubsub_subscription", "azurerm_servicebus_queue"],
        targets: ["scaleway_mnq_sqs_queue", "", "", "", "", "", ""], hint: "or self-host NATS / RabbitMQ" },
    Concept { name: "IAM", sources: &["aws_iam_*", "google_service_account", "google_project_iam_*", "azurerm_role_assignment", "azuread_*"],
        targets: ["scaleway_iam_*", "ovh_iam_policy", "", "stackit_authorization_*", "ionoscloud_user / ionoscloud_group", "exoscale_iam_*", ""], hint: "IAM models differ — redesign rather than translate" },
    Concept { name: "CDN", sources: &["aws_cloudfront_distribution", "google_compute_backend_bucket", "azurerm_cdn_profile", "azurerm_cdn_endpoint"],
        targets: ["scaleway_edge_services_*", "", "", "", "", "", ""], hint: "bunny.net (BunnyWay/bunnynet provider) is an EU CDN" },
];

fn matches(pattern: &str, t: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == t,
        Some((pre, post)) => {
            t.starts_with(pre) && t.ends_with(post) && t.len() >= pre.len() + post.len()
        }
    }
}

/// `(concept, target type, hint)` for a source resource type.
pub fn map_resource(src: &str, target: &str) -> Option<(&'static str, &'static str, &'static str)> {
    let col = TARGETS.iter().position(|t| *t == target);
    CONCEPTS
        .iter()
        .find(|c| c.sources.iter().any(|s| matches(s, src)))
        .map(|c| (c.name, col.map(|i| c.targets[i]).unwrap_or(""), c.hint))
}

fn plan_terraform(ctx: &Context) -> Result<Outcome> {
    let vendor = ctx.require_vendor("aws, gcp or azure")?;
    let prefixes: &[&str] = match vendor.id.as_str() {
        "aws" => &["aws_"],
        "gcp" => &["google_"],
        "azure" => &["azurerm_", "azuread_", "azapi_"],
        other => bail!("terraform-scaffold supports aws, gcp and azure, not {other}"),
    };
    let Some(alt) = ctx.target().filter(|a| !a.terraform_provider.is_empty()) else {
        bail!(
            "target has no Terraform provider; choose one of: {}",
            TARGETS.join(", ")
        );
    };
    let mut res: Vec<TfResource> = parse_terraform(ctx.root)
        .into_iter()
        .filter(|r| prefixes.iter().any(|p| r.kind.starts_with(p)))
        .collect();
    if res.is_empty() {
        return Ok(Outcome {
            changes: vec![],
            notes: vec![format!(
                "No {} Terraform resources found under {}.",
                vendor.name,
                ctx.root.display()
            )],
        });
    }
    res.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));

    let dir = out_dir(&format!("terraform-{}", alt.id));
    let mut providers = format!(
        "# Generated by exodus — target provider for the {} → {} migration.\n\
         terraform {{\n  required_providers {{\n    {} = {{\n      source = \"{}\"\n    }}\n  }}\n}}\n\n\
         provider \"{}\" {{\n  # Credentials are read from the environment; see https://registry.terraform.io/providers/{}/latest/docs\n",
        vendor.name, alt.name, alt.terraform_provider, alt.terraform_source, alt.terraform_provider, alt.terraform_source
    );
    if alt.id == "scaleway" && !alt.s3_region.is_empty() {
        let _ = writeln!(providers, "  region = \"{}\"", alt.s3_region);
    }
    providers.push_str("}\n");

    let mut main = format!(
        "# Generated by exodus — scaffold of {} equivalents for your {} resources.\n\
         # Every block needs its arguments filled in: this file is a checklist, not a\n\
         # drop-in translation. Commented blocks have no direct equivalent.\n\n",
        alt.name, vendor.name
    );
    let mut report = format!(
        "# Terraform mapping: {} → {}\n\n| Source resource | Location | Concept | Target resource | Notes |\n|---|---|---|---|---|\n",
        vendor.name, alt.name
    );
    let (mut mapped, mut manual) = (0, 0);
    for r in &res {
        let addr = format!("{}.{}", r.kind, r.name);
        let loc = format!("{}:{}", r.file, r.line);
        match map_resource(&r.kind, &alt.id) {
            Some((concept, target, hint))
                if !target.is_empty() && !target.contains(['*', '(', ' ', '/']) =>
            {
                mapped += 1;
                let _ = writeln!(
                    report,
                    "| `{addr}` | `{loc}` | {concept} | `{target}` | {hint} |"
                );
                let _ = write!(main, "# {addr} ({loc})\nresource \"{target}\" \"{}\" {{\n  # TODO: translate arguments", r.name);
                if r.attrs.is_empty() {
                    main.push_str("\n}\n\n");
                } else {
                    main.push_str(" from the original:\n");
                    for (k, v) in &r.attrs {
                        let _ = writeln!(main, "  #   {k} = \"{v}\"");
                    }
                    main.push_str("}\n\n");
                }
            }
            Some((concept, target, hint)) if !target.is_empty() => {
                mapped += 1;
                let _ = writeln!(
                    report,
                    "| `{addr}` | `{loc}` | {concept} | {target} | {hint} |"
                );
                let _ = writeln!(main, "# {addr} ({loc}) → {target}\n");
            }
            Some((concept, _, hint)) => {
                manual += 1;
                let _ = writeln!(
                    report,
                    "| `{addr}` | `{loc}` | {concept} | ⚠ no native equivalent | {hint} |"
                );
                let _ = writeln!(
                    main,
                    "# {addr} ({loc}): no native {} equivalent for {concept}. {hint}\n",
                    alt.name
                );
            }
            None => {
                manual += 1;
                let _ = writeln!(report, "| `{addr}` | `{loc}` | ? | ⚠ manual review | |");
                let _ = writeln!(
                    main,
                    "# {addr} ({loc}): not in the exodus mapping table — review manually.\n"
                );
            }
        }
    }
    let _ = writeln!(
        report,
        "\n**{mapped}** resources mapped, **{manual}** need manual work."
    );
    Ok(Outcome {
        changes: vec![
            Change::write(
                format!("{dir}/providers.tf"),
                providers,
                format!("{} provider", alt.terraform_source),
            ),
            Change::write(
                format!("{dir}/main.tf"),
                main,
                format!("{mapped} resource stubs"),
            ),
            Change::write(
                format!("{dir}/MAPPING.md"),
                report,
                format!("{mapped} mapped / {manual} manual"),
            ),
        ],
        notes: vec![
            format!("Fill in {dir}/main.tf, then run `terraform init && terraform plan` there."),
            "Keep the old and new stacks side by side; cut over service by service.".into(),
            "Store the new state in EU object storage (S3 backend with a custom endpoint).".into(),
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::super::testutil::*;
    use super::*;

    #[test]
    fn scaffolds_hetzner() {
        let dir = copy_sample();
        let o = run("terraform-scaffold", dir.path(), "aws", "hetzner", &[]).unwrap();
        let mapping = &o
            .changes
            .iter()
            .find(|c| c.path.ends_with("MAPPING.md"))
            .unwrap()
            .content;
        for want in ["hcloud_server", "aws_glue_job.etl", "no native equivalent"] {
            assert!(mapping.contains(want), "missing {want}:\n{mapping}");
        }
        assert_eq!(
            map_resource("azurerm_dns_cname_record", "scaleway").map(|m| (m.0, m.1)),
            Some(("DNS record", "scaleway_domain_record"))
        );
    }
}
