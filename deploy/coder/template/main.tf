terraform {
  required_providers {
    coder = {
      source  = "coder/coder"
      version = "2.20.0"
    }
    kubernetes = {
      source  = "hashicorp/kubernetes"
      version = "3.6.0"
    }
  }
}

variable "image" {
  type        = string
  description = "The workspace image, built from deploy/coder/claude-code."
  default     = "l8s-claude-code:dev"
}

variable "model" {
  type        = string
  description = "The model Codex and Claude Code ask the gateway for, by its name in the chart's models."
}

variable "context_tokens" {
  type        = number
  description = "The ctxSize of the engine that serves the model, so the agents know how much their context holds."
}

variable "max_output_tokens" {
  type        = number
  description = "The most tokens Claude Code asks for in one answer, which it keeps room for inside context_tokens: an eighth of it, at most 8,192."
  default     = 8192
}

variable "gateway" {
  type        = string
  description = "The Lemonnetes gateway's address, https://RELEASE.NAMESPACE.svc:PORT for its chart's release."
  default     = "https://lemonade.lemonade.svc:13308"
}

data "coder_workspace" "me" {}
data "coder_workspace_owner" "me" {}

data "coder_parameter" "git_name" {
  name         = "git_name"
  display_name = "Git name"
  description  = "The name on the agent's commits."
  type         = "string"
  mutable      = true
  default      = coalesce(data.coder_workspace_owner.me.full_name, data.coder_workspace_owner.me.name)
}

data "coder_parameter" "git_email" {
  name         = "git_email"
  display_name = "Git email"
  description  = "The email on the agent's commits."
  type         = "string"
  mutable      = true
  default      = data.coder_workspace_owner.me.email
}

data "coder_parameter" "permissions" {
  name         = "permissions"
  display_name = "The agents' permissions"
  description  = "Whether a person approves the agent's commands, or the agent works alone."
  type         = "string"
  mutable      = true
  default      = "ask"
  option {
    name        = "Ask a person"
    value       = "ask"
    description = "Codex asks before each command, and Claude Code before each command it isn't sure of."
  }
  option {
    name        = "Agentic"
    value       = "agentic"
    description = "Codex runs every command without asking. Claude Code runs edits, Git, Helm, Python, pytest, typos, and the gateway's tools without asking, and refuses other commands, not waiting on them. Git and Python run any program, so the pod is the boundary."
  }
}

locals {
  name = "coder-${data.coder_workspace.me.id}"
  # bash reads ~/.bash_login only without ~/.bash_profile, which is always here.
  startup_files = [".bash_profile", ".profile", ".bashrc", ".bash_logout"]
  labels = {
    "app.kubernetes.io/name"     = "coder-workspace"
    "app.kubernetes.io/instance" = local.name
  }
  claude_code = {
    ANTHROPIC_BASE_URL             = var.gateway
    NODE_EXTRA_CA_CERTS            = "/etc/l8s/ca.crt"
    ANTHROPIC_MODEL                = var.model
    ANTHROPIC_DEFAULT_OPUS_MODEL   = var.model
    ANTHROPIC_DEFAULT_SONNET_MODEL = var.model
    ANTHROPIC_DEFAULT_HAIKU_MODEL  = var.model
    CLAUDE_CODE_SUBAGENT_MODEL     = var.model
    CLAUDE_CODE_MAX_CONTEXT_TOKENS = tostring(var.context_tokens)
    CLAUDE_CODE_MAX_OUTPUT_TOKENS  = tostring(var.max_output_tokens)
    # A tool's answer, such as the code runner's up to 128 KiB, would otherwise fill a 32K context.
    MAX_MCP_OUTPUT_TOKENS                    = "4000"
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC = "1"
    CLAUDE_CODE_ATTRIBUTION_HEADER           = "0"
    DISABLE_AUTOUPDATER                      = "1"
  }
  # /etc/codex/config.toml, which a person's own config.toml can change.
  codex_config = <<-EOT
    model = ${jsonencode(var.model)}
    model_context_window = ${var.context_tokens}

    [analytics]
    enabled = false

    # The gateway serves only function tools, and Codex sends this one in a namespace.
    [tools]
    experimental_request_user_input = { enabled = false }

    [projects."/home/coder"]
    trust_level = "trusted"
  EOT
  # /etc/codex/requirements.toml, which no config.toml overrides. An empty mcp_servers allows none, since Codex sends
  # an MCP server's tools in a namespace too.
  codex_requirements = <<-EOT
    model_provider = "l8s"
    allowed_model_providers = ["l8s"]
    check_for_update_on_startup = false
    allowed_web_search_modes = ["disabled"]
    allow_login_shell = false
    allow_managed_hooks_only = true
    mcp_servers = {}
    ${data.coder_parameter.permissions.value == "ask" ? "allowed_approval_policies = [\"untrusted\", \"on-request\"]" : ""}

    [features]
    multi_agent = false
    goals = false

    [feedback]
    enabled = false

    [otel]
    exporter = "none"
    trace_exporter = "none"
    metrics_exporter = "none"

    [model_providers.l8s]
    name = "Lemonnetes"
    base_url = ${jsonencode("${var.gateway}/v1")}
    wire_api = "responses"

    [model_providers.l8s.auth]
    command = "printenv"
    args = ["ANTHROPIC_AUTH_TOKEN"]
  EOT
}

resource "coder_agent" "main" {
  os   = "linux"
  arch = "amd64"
  dir  = "/home/coder"
  # The agent's token is in the environment the AI agent runs in, so it mustn't reach the person's Git keys or tokens.
  api_key_scope = "no_user_data"
  env = {
    GIT_AUTHOR_NAME     = data.coder_parameter.git_name.value
    GIT_AUTHOR_EMAIL    = data.coder_parameter.git_email.value
    GIT_COMMITTER_NAME  = data.coder_parameter.git_name.value
    GIT_COMMITTER_EMAIL = data.coder_parameter.git_email.value
  }
  # Claude Code's first start in a new home: no theme picker or security notes, and the home folder trusted, which
  # Claude Code itself never saves. Blocking, so no session starts before it.
  startup_script          = "[ -e ~/.claude.json ] || echo '${jsonencode({ hasCompletedOnboarding = true, projects = { "/home/coder" = { hasTrustDialogAccepted = true } } })}' > ~/.claude.json"
  startup_script_behavior = "blocking"
}

resource "coder_app" "codex" {
  agent_id     = coder_agent.main.id
  slug         = "codex"
  display_name = "Codex"
  icon         = "/icon/openai.svg"
  command      = data.coder_parameter.permissions.value == "agentic" ? "codex --dangerously-bypass-approvals-and-sandbox" : "codex"
  order        = 1
}

resource "coder_app" "claude" {
  agent_id     = coder_agent.main.id
  slug         = "claude"
  display_name = "Claude Code"
  icon         = "/icon/claude.svg"
  command      = "claude"
  order        = 2
}

resource "kubernetes_persistent_volume_claim_v1" "home" {
  metadata {
    name      = "${local.name}-home"
    namespace = "agents"
    labels    = local.labels
  }
  wait_until_bound = false
  spec {
    access_modes = ["ReadWriteOnce"]
    resources {
      requests = {
        storage = "10Gi"
      }
    }
  }
  lifecycle {
    ignore_changes = all
  }
}

resource "kubernetes_deployment_v1" "main" {
  count            = data.coder_workspace.me.start_count
  wait_for_rollout = false
  metadata {
    name      = local.name
    namespace = "agents"
    labels    = local.labels
  }
  spec {
    replicas = 1
    selector {
      match_labels = local.labels
    }
    strategy {
      type = "Recreate"
    }
    template {
      metadata {
        labels = local.labels
      }
      spec {
        automount_service_account_token = false
        security_context {
          run_as_user     = 1000
          run_as_group    = 1000
          run_as_non_root = true
          fs_group        = 1000
          seccomp_profile {
            type = "RuntimeDefault"
          }
        }
        # Managed settings can't come from the home folder, which the agent writes, so the mode's rules, the gateway as the
        # one endpoint the agents may use, and its tools as Claude Code's one MCP server, go from here into a volume the
        # agent's container sees read-only, as do the image's shell startup files, over the home folder's.
        init_container {
          name    = "mode"
          image   = var.image
          command = ["sh", "-c", "mkdir -p /managed/settings.d && cp \"/etc/claude-code/$MODE.json\" /managed/settings.d/ && printf '%s\\n' \"$PIN\" > /managed/settings.d/gateway.json && printf '%s\\n' \"$MCP\" > /managed/mcp.json && mkdir -p /managed/codex && printf '%s' \"$CODEX_CONFIG\" > /managed/codex/config.toml && printf '%s' \"$CODEX_REQUIREMENTS\" > /managed/codex/requirements.toml && mkdir -p /managed/home && cd /etc/skel && cp ${join(" ", local.startup_files)} /managed/home/"]
          env {
            name  = "MODE"
            value = data.coder_parameter.permissions.value
          }
          env {
            name  = "PIN"
            value = jsonencode({ env = { ANTHROPIC_BASE_URL = var.gateway } })
          }
          env {
            name  = "MCP"
            value = jsonencode({ mcpServers = { l8s = { type = "http", url = "${var.gateway}/mcp", headers = { Authorization = "Bearer $${L8S_KEY}" } } } })
          }
          env {
            name  = "CODEX_CONFIG"
            value = local.codex_config
          }
          env {
            name  = "CODEX_REQUIREMENTS"
            value = local.codex_requirements
          }
          security_context {
            run_as_non_root            = true
            allow_privilege_escalation = false
            capabilities {
              drop = ["ALL"]
            }
          }
          volume_mount {
            name       = "managed-settings"
            mount_path = "/managed"
          }
        }
        container {
          name    = "dev"
          image   = var.image
          command = ["sh", "-c", coder_agent.main.init_script]
          security_context {
            # Unset, the provider writes false here, which restricted Pod Security refuses.
            run_as_non_root            = true
            allow_privilege_escalation = false
            capabilities {
              drop = ["ALL"]
            }
          }
          env {
            name  = "CODER_AGENT_TOKEN"
            value = coder_agent.main.token
          }
          env {
            name = "ANTHROPIC_AUTH_TOKEN"
            value_from {
              secret_key_ref {
                name = "l8s-key-${data.coder_workspace_owner.me.id}"
                key  = "key"
              }
            }
          }
          # Claude Code leaves ANTHROPIC_AUTH_TOKEN empty in an MCP server's headers, so /mcp takes the key by this name.
          env {
            name = "L8S_KEY"
            value_from {
              secret_key_ref {
                name = "l8s-key-${data.coder_workspace_owner.me.id}"
                key  = "key"
              }
            }
          }
          env {
            name  = "CODEX_CA_CERTIFICATE"
            value = "/etc/l8s/ca.crt"
          }
          dynamic "env" {
            for_each = local.claude_code
            content {
              name  = env.key
              value = env.value
            }
          }
          resources {
            requests = {
              cpu    = "250m"
              memory = "512Mi"
            }
            limits = {
              cpu    = "2"
              memory = "2Gi"
            }
          }
          volume_mount {
            name       = "home"
            mount_path = "/home/coder"
          }
          volume_mount {
            name       = "l8s-ca"
            mount_path = "/etc/l8s"
            read_only  = true
          }
          volume_mount {
            name       = "managed-settings"
            mount_path = "/etc/claude-code/managed-settings.d"
            sub_path   = "settings.d"
            read_only  = true
          }
          volume_mount {
            name       = "managed-settings"
            mount_path = "/etc/claude-code/managed-mcp.json"
            sub_path   = "mcp.json"
            read_only  = true
          }
          volume_mount {
            name       = "managed-settings"
            mount_path = "/etc/codex"
            sub_path   = "codex"
            read_only  = true
          }
          dynamic "volume_mount" {
            for_each = local.startup_files
            content {
              name       = "managed-settings"
              mount_path = "/home/coder/${volume_mount.value}"
              sub_path   = "home/${volume_mount.value}"
              read_only  = true
            }
          }
        }
        volume {
          name = "home"
          persistent_volume_claim {
            claim_name = kubernetes_persistent_volume_claim_v1.home.metadata[0].name
          }
        }
        volume {
          name = "l8s-ca"
          config_map {
            name = "l8s-ca"
          }
        }
        volume {
          name = "managed-settings"
          empty_dir {}
        }
      }
    }
  }
}
