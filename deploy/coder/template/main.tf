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
  description = "The workspace image, built from deploy/coder/workspace."
  default     = "l8s-workspace:dev"
}

variable "model" {
  type        = string
  description = "The model Claude Code and Codex ask the gateway for, by its name in the chart's models."
}

variable "context_tokens" {
  type        = number
  description = "The ctxSize of the engine that serves the model, so the agents know how much its context holds."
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
  description  = "Whether a person approves the agents' commands, or the agents work alone."
  type         = "string"
  mutable      = true
  default      = "ask"
  option {
    name        = "Ask a person"
    value       = "ask"
    description = "Claude Code asks before each command it isn't sure of; Codex asks to run each command outside its sandbox, which can't start in a workspace."
  }
  option {
    name        = "Agentic"
    value       = "agentic"
    description = "Claude Code runs edits, Git, Helm, Python, typos, and the gateway's tools without asking, and refuses anything else; Codex runs every command without asking."
  }
}

locals {
  name = "coder-${data.coder_workspace.me.id}"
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
  # The image reads it at /etc/codex/config.toml, so it applies to every Codex in the workspace.
  codex = <<-EOT
    model = ${jsonencode(var.model)}
    model_provider = "l8s"
    model_context_window = ${var.context_tokens}
    check_for_update_on_startup = false
    web_search = "disabled"

    [projects."/home/coder"]
    trust_level = "trusted"

    [model_providers.l8s]
    name = "Lemonnetes"
    base_url = ${jsonencode("${var.gateway}/v1")}
    wire_api = "responses"
    env_key = "L8S_KEY"

    [analytics]
    enabled = false

    [feedback]
    enabled = false

    [otel]
    metrics_exporter = "none"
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

resource "coder_app" "claude" {
  agent_id     = coder_agent.main.id
  slug         = "claude"
  display_name = "Claude Code"
  icon         = "/icon/claude.svg"
  command      = data.coder_parameter.permissions.value == "agentic" ? "claude --settings /etc/claude-code/agentic.json" : "claude"
}

resource "coder_app" "codex" {
  agent_id     = coder_agent.main.id
  slug         = "codex"
  display_name = "Codex"
  icon         = "/icon/openai.svg"
  command      = data.coder_parameter.permissions.value == "agentic" ? "codex --dangerously-bypass-approvals-and-sandbox" : "codex"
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
        annotations = {
          "l8s.lemonade-server.ai/codex-config" = local.codex
        }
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
            name  = "CODEX_CA_CERTIFICATE"
            value = "/etc/l8s/ca.crt"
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
            name       = "l8s"
            mount_path = "/etc/l8s"
            read_only  = true
          }
        }
        volume {
          name = "home"
          persistent_volume_claim {
            claim_name = kubernetes_persistent_volume_claim_v1.home.metadata[0].name
          }
        }
        volume {
          name = "l8s"
          projected {
            sources {
              config_map {
                name = "l8s-ca"
              }
            }
            sources {
              downward_api {
                items {
                  path = "codex.toml"
                  field_ref {
                    field_path = "metadata.annotations['l8s.lemonade-server.ai/codex-config']"
                  }
                }
              }
            }
          }
        }
      }
    }
  }
}
