package migrate

import (
	"bytes"
	"fmt"
	"regexp"
	"sort"
	"strings"
)

func init() {
	register(&Automation{
		ID:          "terraform-scaffold",
		Title:       "Map Terraform resources to an EU cloud",
		Description: "Inventories AWS/GCP/Azure resources in your Terraform code and generates a provider config, resource scaffold and mapping report for the target cloud.",
		NeedsVendor: true,
		Plan:        planTerraform,
	})
}

// TFResource is a resource block found in Terraform code.
type TFResource struct {
	Type, Name, File string
	Line             int
	Attrs            map[string]string // simple top-level string attributes
}

var (
	tfBlockRe = regexp.MustCompile(`(?m)^resource\s+"([a-z0-9_]+)"\s+"([A-Za-z0-9_-]+)"\s*\{`)
	tfAttrRe  = regexp.MustCompile(`(?m)^\s{2}([a-z_]+)\s*=\s*"([^"$]*)"\s*$`)
)

// ParseTerraform returns all resource blocks under root.
func ParseTerraform(root string) ([]TFResource, error) {
	var out []TFResource
	err := walkText(root, map[string]bool{".tf": true}, func(rel string, data []byte) error {
		locs := tfBlockRe.FindAllSubmatchIndex(data, -1)
		for i, l := range locs {
			end := len(data)
			if i+1 < len(locs) {
				end = locs[i+1][0]
			}
			body := data[l[1]:end]
			r := TFResource{
				Type: string(data[l[2]:l[3]]), Name: string(data[l[4]:l[5]]), File: rel,
				Line:  bytes.Count(data[:l[0]], []byte("\n")) + 1,
				Attrs: map[string]string{},
			}
			for _, a := range tfAttrRe.FindAllSubmatch(body, -1) {
				if _, dup := r.Attrs[string(a[1])]; !dup {
					r.Attrs[string(a[1])] = string(a[2])
				}
			}
			out = append(out, r)
		}
		return nil
	})
	return out, err
}

// targets in column order of the mapping table.
var tfTargets = []string{"scaleway", "ovhcloud", "hetzner", "stackit", "ionos", "exoscale", "upcloud"}

type tfConcept struct {
	name    string
	sources []string // exact types, or prefixes ending in "*"
	targets []string // aligned with tfTargets; "" = no native equivalent
	hint    string
}

var tfConcepts = []tfConcept{
	{"virtual machine", []string{"aws_instance", "aws_launch_template", "google_compute_instance", "google_compute_instance_template", "azurerm_linux_virtual_machine", "azurerm_windows_virtual_machine", "azurerm_virtual_machine"},
		[]string{"scaleway_instance_server", "ovh_cloud_project_instance", "hcloud_server", "stackit_server", "ionoscloud_server", "exoscale_compute_instance", "upcloud_server"}, ""},
	{"autoscaling group", []string{"aws_autoscaling_group", "google_compute_instance_group_manager", "azurerm_linux_virtual_machine_scale_set"},
		[]string{"scaleway_autoscaling_instance_group", "", "", "", "", "exoscale_instance_pool", ""}, "consider running the workload on managed Kubernetes"},
	{"object storage bucket", []string{"aws_s3_bucket", "google_storage_bucket", "azurerm_storage_container", "azurerm_storage_account"},
		[]string{"scaleway_object_bucket", "ovh_cloud_project_storage", "", "stackit_objectstorage_bucket", "ionoscloud_s3_bucket", "", "upcloud_managed_object_storage"}, "S3-compatible: the aws provider with a custom endpoint also works; copy data with `exodus migrate rclone-s3`"},
	{"bucket configuration", []string{"aws_s3_bucket_*"},
		[]string{"scaleway_object_bucket_*", "", "", "", "ionoscloud_s3_bucket_*", "", ""}, "versioning, lifecycle, CORS and policies are configured per provider"},
	{"kubernetes cluster", []string{"aws_eks_cluster", "google_container_cluster", "azurerm_kubernetes_cluster"},
		[]string{"scaleway_k8s_cluster", "ovh_cloud_project_kube", "", "stackit_ske_cluster", "ionoscloud_k8s_cluster", "exoscale_sks_cluster", "upcloud_kubernetes_cluster"}, "Hetzner has no managed Kubernetes: use the kube-hetzner module or hetzner-k3s"},
	{"kubernetes node pool", []string{"aws_eks_node_group", "google_container_node_pool", "azurerm_kubernetes_cluster_node_pool"},
		[]string{"scaleway_k8s_pool", "ovh_cloud_project_kube_nodepool", "", "stackit_ske_cluster (node_pools block)", "ionoscloud_k8s_node_pool", "exoscale_sks_nodepool", "upcloud_kubernetes_node_group"}, ""},
	{"managed SQL database", []string{"aws_db_instance", "aws_rds_cluster", "aws_rds_cluster_instance", "google_sql_database_instance", "azurerm_postgresql_flexible_server", "azurerm_postgresql_server", "azurerm_mysql_flexible_server", "azurerm_mssql_server"},
		[]string{"scaleway_rdb_instance", "ovh_cloud_project_database", "", "stackit_postgresflex_instance", "ionoscloud_pg_cluster", "exoscale_dbaas", "upcloud_managed_database_postgresql"}, "migrate data with pg_dump/pg_restore or logical replication"},
	{"cache (Redis/Valkey)", []string{"aws_elasticache_cluster", "aws_elasticache_replication_group", "google_redis_instance", "azurerm_redis_cache"},
		[]string{"scaleway_redis_cluster", "ovh_cloud_project_database", "", "stackit_redis_instance", "", "exoscale_dbaas", ""}, ""},
	{"private network", []string{"aws_vpc", "google_compute_network", "azurerm_virtual_network"},
		[]string{"scaleway_vpc", "ovh_cloud_project_network_private", "hcloud_network", "stackit_network", "ionoscloud_lan", "exoscale_private_network", "upcloud_network"}, ""},
	{"subnet", []string{"aws_subnet", "google_compute_subnetwork", "azurerm_subnet"},
		[]string{"scaleway_vpc_private_network", "ovh_cloud_project_network_private_subnet", "hcloud_network_subnet", "", "", "", ""}, ""},
	{"firewall / security group", []string{"aws_security_group", "aws_security_group_rule", "aws_vpc_security_group_*", "google_compute_firewall", "azurerm_network_security_group", "azurerm_network_security_rule"},
		[]string{"scaleway_instance_security_group", "openstack_networking_secgroup_v2", "hcloud_firewall", "stackit_security_group", "ionoscloud_firewall", "exoscale_security_group", "upcloud_firewall_rules"}, ""},
	{"load balancer", []string{"aws_lb", "aws_alb", "aws_elb", "aws_lb_listener", "aws_lb_target_group", "google_compute_forwarding_rule", "google_compute_backend_service", "azurerm_lb", "azurerm_application_gateway"},
		[]string{"scaleway_lb", "ovh_cloud_project_loadbalancer", "hcloud_load_balancer", "stackit_loadbalancer", "ionoscloud_networkloadbalancer", "exoscale_nlb", "upcloud_loadbalancer"}, ""},
	{"public IP", []string{"aws_eip", "google_compute_address", "google_compute_global_address", "azurerm_public_ip"},
		[]string{"scaleway_instance_ip", "", "hcloud_primary_ip", "stackit_public_ip", "ionoscloud_ipblock", "exoscale_elastic_ip", "upcloud_floating_ip_address"}, ""},
	{"block volume", []string{"aws_ebs_volume", "aws_volume_attachment", "google_compute_disk", "azurerm_managed_disk"},
		[]string{"scaleway_block_volume", "openstack_blockstorage_volume_v3", "hcloud_volume", "stackit_volume", "ionoscloud_volume", "exoscale_block_storage_volume", "upcloud_storage"}, ""},
	{"SSH key", []string{"aws_key_pair", "google_os_login_ssh_public_key", "azurerm_ssh_public_key"},
		[]string{"scaleway_iam_ssh_key", "openstack_compute_keypair_v2", "hcloud_ssh_key", "stackit_key_pair", "", "exoscale_ssh_key", ""}, ""},
	{"DNS zone", []string{"aws_route53_zone", "google_dns_managed_zone", "azurerm_dns_zone"},
		[]string{"scaleway_domain_zone", "ovh_domain_zone", "hetznerdns_zone", "stackit_dns_zone", "ionoscloud_dns_zone", "exoscale_domain", ""}, "or move DNS to deSEC / bunny.net"},
	{"DNS record", []string{"aws_route53_record", "google_dns_record_set", "azurerm_dns_*_record"},
		[]string{"scaleway_domain_record", "ovh_domain_zone_record", "hetznerdns_record", "stackit_dns_record_set", "ionoscloud_dns_record", "exoscale_domain_record", ""}, ""},
	{"container registry", []string{"aws_ecr_repository", "google_artifact_registry_repository", "google_container_registry", "azurerm_container_registry"},
		[]string{"scaleway_registry_namespace", "ovh_cloud_project_containerregistry", "", "", "ionoscloud_container_registry", "", ""}, "or use your forge's package registry (Codeberg/Forgejo)"},
	{"serverless function", []string{"aws_lambda_function", "google_cloudfunctions_function", "google_cloudfunctions2_function", "azurerm_function_app", "azurerm_linux_function_app"},
		[]string{"scaleway_function", "", "", "", "", "", ""}, "or package as a container and run on serverless containers / Kubernetes"},
	{"serverless container", []string{"google_cloud_run_service", "google_cloud_run_v2_service", "aws_apprunner_service", "aws_ecs_service", "aws_ecs_task_definition", "azurerm_container_app"},
		[]string{"scaleway_container", "", "", "", "", "", ""}, "Clever Cloud, Scalingo and Koyeb also run containers"},
	{"secret", []string{"aws_secretsmanager_secret", "aws_secretsmanager_secret_version", "aws_ssm_parameter", "google_secret_manager_secret", "azurerm_key_vault_secret"},
		[]string{"scaleway_secret", "", "", "stackit_secretsmanager_instance", "", "", ""}, "or run OpenBao / Vault on your new cloud"},
	{"KMS key", []string{"aws_kms_key", "google_kms_crypto_key", "azurerm_key_vault_key"},
		[]string{"scaleway_key_manager_key", "", "", "", "", "", ""}, ""},
	{"message queue", []string{"aws_sqs_queue", "aws_sns_topic", "google_pubsub_topic", "google_pubsub_subscription", "azurerm_servicebus_queue"},
		[]string{"scaleway_mnq_sqs_queue", "", "", "", "", "", ""}, "or self-host NATS / RabbitMQ"},
	{"IAM", []string{"aws_iam_*", "google_service_account", "google_project_iam_*", "azurerm_role_assignment", "azuread_*"},
		[]string{"scaleway_iam_*", "ovh_iam_policy", "", "stackit_authorization_*", "ionoscloud_user / ionoscloud_group", "exoscale_iam_*", ""}, "IAM models differ — redesign rather than translate"},
	{"CDN", []string{"aws_cloudfront_distribution", "google_compute_backend_bucket", "azurerm_cdn_profile", "azurerm_cdn_endpoint"},
		[]string{"scaleway_edge_services_*", "", "", "", "", "", ""}, "bunny.net (BunnyWay/bunnynet provider) is an EU CDN"},
}

func matchType(pattern, t string) bool {
	if strings.HasSuffix(pattern, "*") {
		return strings.HasPrefix(t, strings.TrimSuffix(pattern, "*"))
	}
	if strings.Contains(pattern, "*") { // azurerm_dns_*_record
		parts := strings.SplitN(pattern, "*", 2)
		return strings.HasPrefix(t, parts[0]) && strings.HasSuffix(t, parts[1])
	}
	return pattern == t
}

// MapResource returns the concept and target resource for a source type.
func MapResource(srcType, target string) (concept, targetType, hint string, ok bool) {
	col := -1
	for i, t := range tfTargets {
		if t == target {
			col = i
		}
	}
	for _, c := range tfConcepts {
		for _, s := range c.sources {
			if matchType(s, srcType) {
				if col >= 0 {
					targetType = c.targets[col]
				}
				return c.name, targetType, c.hint, true
			}
		}
	}
	return "", "", "", false
}

var vendorTFPrefixes = map[string][]string{
	"aws":   {"aws_"},
	"gcp":   {"google_"},
	"azure": {"azurerm_", "azuread_", "azapi_"},
}

func planTerraform(ctx *Context) (*Result, error) {
	if ctx.Vendor == nil {
		return nil, fmt.Errorf("--vendor is required (aws, gcp or azure)")
	}
	prefixes, ok := vendorTFPrefixes[ctx.Vendor.ID]
	if !ok {
		return nil, fmt.Errorf("terraform-scaffold supports aws, gcp and azure, not %s", ctx.Vendor.ID)
	}
	alt := ctx.Alt
	if alt == nil {
		alt = ctx.AltFor(ctx.Vendor)
	}
	if alt == nil || alt.TerraformProvider == "" {
		return nil, fmt.Errorf("target has no Terraform provider; choose one of: %s", strings.Join(tfTargets, ", "))
	}
	all, err := ParseTerraform(ctx.Root)
	if err != nil {
		return nil, err
	}
	var res []TFResource
	for _, r := range all {
		for _, p := range prefixes {
			if strings.HasPrefix(r.Type, p) {
				res = append(res, r)
			}
		}
	}
	if len(res) == 0 {
		return &Result{Notes: []string{"No " + ctx.Vendor.Name + " Terraform resources found under " + ctx.Root + "."}}, nil
	}
	sort.SliceStable(res, func(i, j int) bool {
		if res[i].File != res[j].File {
			return res[i].File < res[j].File
		}
		return res[i].Line < res[j].Line
	})

	dir := outDir("terraform-" + alt.ID)
	var providers, main, report strings.Builder
	fmt.Fprintf(&providers, "# Generated by exodus — target provider for the %s → %s migration.\n", ctx.Vendor.Name, alt.Name)
	fmt.Fprintf(&providers, "terraform {\n  required_providers {\n    %s = {\n      source = %q\n    }\n  }\n}\n\n", alt.TerraformProvider, alt.TerraformSource)
	fmt.Fprintf(&providers, "provider %q {\n  # Credentials are read from the environment; see https://registry.terraform.io/providers/%s/latest/docs\n", alt.TerraformProvider, alt.TerraformSource)
	if alt.S3Region != "" && alt.ID == "scaleway" {
		fmt.Fprintf(&providers, "  region = %q\n", alt.S3Region)
	}
	providers.WriteString("}\n")

	fmt.Fprintf(&main, "# Generated by exodus — scaffold of %s equivalents for your %s resources.\n", alt.Name, ctx.Vendor.Name)
	main.WriteString("# Every block needs its arguments filled in: this file is a checklist, not a\n# drop-in translation. Commented blocks have no direct equivalent.\n\n")

	fmt.Fprintf(&report, "# Terraform mapping: %s → %s\n\n", ctx.Vendor.Name, alt.Name)
	report.WriteString("| Source resource | Location | Concept | Target resource | Notes |\n|---|---|---|---|---|\n")
	mapped, unmapped := 0, 0
	for _, r := range res {
		concept, target, hint, ok := MapResource(r.Type, alt.ID)
		addr := r.Type + "." + r.Name
		loc := fmt.Sprintf("%s:%d", r.File, r.Line)
		switch {
		case ok && target != "" && !strings.ContainsAny(target, "*( /"):
			mapped++
			fmt.Fprintf(&report, "| `%s` | `%s` | %s | `%s` | %s |\n", addr, loc, concept, target, hint)
			fmt.Fprintf(&main, "# %s (%s)\nresource %q %q {\n  # TODO: translate arguments", addr, loc, target, r.Name)
			if len(r.Attrs) > 0 {
				keys := make([]string, 0, len(r.Attrs))
				for k := range r.Attrs {
					keys = append(keys, k)
				}
				sort.Strings(keys)
				main.WriteString(" from the original:\n")
				for _, k := range keys {
					fmt.Fprintf(&main, "  #   %s = %q\n", k, r.Attrs[k])
				}
				main.WriteString("}\n\n")
			} else {
				main.WriteString("\n}\n\n")
			}
		case ok && target != "":
			mapped++
			fmt.Fprintf(&report, "| `%s` | `%s` | %s | %s | %s |\n", addr, loc, concept, target, hint)
			fmt.Fprintf(&main, "# %s (%s) → %s\n\n", addr, loc, target)
		case ok:
			unmapped++
			fmt.Fprintf(&report, "| `%s` | `%s` | %s | ⚠ no native equivalent | %s |\n", addr, loc, concept, hint)
			fmt.Fprintf(&main, "# %s (%s): no native %s equivalent for %s. %s\n\n", addr, loc, alt.Name, concept, hint)
		default:
			unmapped++
			fmt.Fprintf(&report, "| `%s` | `%s` | ? | ⚠ manual review | |\n", addr, loc)
			fmt.Fprintf(&main, "# %s (%s): not in the exodus mapping table — review manually.\n\n", addr, loc)
		}
	}
	fmt.Fprintf(&report, "\n**%d** resources mapped, **%d** need manual work.\n", mapped, unmapped)

	result := &Result{Changes: []Change{
		{Kind: Write, Path: dir + "/providers.tf", Content: []byte(providers.String()), Summary: alt.TerraformSource + " provider"},
		{Kind: Write, Path: dir + "/main.tf", Content: []byte(main.String()), Summary: fmt.Sprintf("%d resource stubs", mapped)},
		{Kind: Write, Path: dir + "/MAPPING.md", Content: []byte(report.String()), Summary: fmt.Sprintf("%d mapped / %d manual", mapped, unmapped)},
	}}
	result.Notes = append(result.Notes,
		fmt.Sprintf("Fill in %s/main.tf, then run `terraform init && terraform plan` there.", dir),
		"Keep the old and new stacks side by side; cut over service by service.",
		"Store the new state in EU object storage (S3 backend with a custom endpoint).")
	return result, nil
}
