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
  description = "The model Claude Code asks the gateway for, by its name in the chart's models."
}

variable "context_tokens" {
  type        = number
  description = "The ctxSize of the engine that serves the model, so Claude Code knows how much its context holds."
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
  display_name = "Claude Code's permissions"
  description  = "Whether a person approves the agent's commands, or the agent works alone."
  type         = "string"
  mutable      = true
  default      = "ask"
  option {
    name        = "Ask a person"
    value       = "ask"
    description = "Claude Code asks before each command it isn't sure of."
  }
  option {
    name        = "Agentic"
    value       = "agentic"
    description = "Edits, Git, Helm, Python, typos, and the gateway's tools run without asking; anything else is refused, not waited on."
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
}

resource "coder_app" "claude" {
  agent_id     = coder_agent.main.id
  slug         = "claude"
  display_name = "Claude Code"
  icon         = "/icon/claude.svg"
  command      = data.coder_parameter.permissions.value == "agentic" ? "claude --settings /etc/claude-code/agentic.json" : "claude"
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

locals {
  # kubernetes_deployment_v1's typed schema has no hostUsers argument yet (hashicorp/terraform-provider-kubernetes
  # issue 2818), so the workspace pod goes through kubernetes_manifest, which sends the object as written.
  workspace_pod_spec = {
    automountServiceAccountToken = false
    # A user namespace of its own, not the host's, since K3s's containerd 2.3.7-k3s1 and Kubernetes 1.37 both meet
    # UserNamespacesSupport's minimums (containerd 2.0+, stable and locked on since 1.36); the node's kernel also
    # needs idmap mount support (Linux 6.3+, on the filesystem under /var/lib/kubelet/pods and every pod volume).
    hostUsers = false
    securityContext = {
      runAsUser      = 1000
      runAsGroup     = 1000
      runAsNonRoot   = true
      fsGroup        = 1000
      seccompProfile = { type = "RuntimeDefault" }
    }
    containers = [
      {
        name    = "dev"
        image   = var.image
        command = ["sh", "-c", coder_agent.main.init_script]
        securityContext = {
          runAsNonRoot             = true
          allowPrivilegeEscalation = false
          capabilities             = { drop = ["ALL"] }
        }
        env = concat(
          [
            { name = "CODER_AGENT_TOKEN", value = coder_agent.main.token },
            {
              name      = "ANTHROPIC_AUTH_TOKEN"
              valueFrom = { secretKeyRef = { name = "l8s-key-${data.coder_workspace_owner.me.id}", key = "key" } }
            },
            # Claude Code leaves ANTHROPIC_AUTH_TOKEN empty in an MCP server's headers, so /mcp takes the key by this name.
            {
              name      = "L8S_KEY"
              valueFrom = { secretKeyRef = { name = "l8s-key-${data.coder_workspace_owner.me.id}", key = "key" } }
            },
          ],
          [for k, v in local.claude_code : { name = k, value = v }]
        )
        resources = {
          requests = { cpu = "250m", memory = "512Mi" }
          limits   = { cpu = "2", memory = "2Gi" }
        }
        volumeMounts = [
          { name = "home", mountPath = "/home/coder" },
          { name = "l8s-ca", mountPath = "/etc/l8s", readOnly = true },
        ]
      }
    ]
    volumes = [
      {
        name                  = "home"
        persistentVolumeClaim = { claimName = kubernetes_persistent_volume_claim_v1.home.metadata[0].name }
      },
      { name = "l8s-ca", configMap = { name = "l8s-ca" } },
    ]
  }
}

resource "kubernetes_manifest" "main" {
  count = data.coder_workspace.me.start_count
  manifest = {
    apiVersion = "apps/v1"
    kind       = "Deployment"
    metadata = {
      name      = local.name
      namespace = "agents"
      labels    = local.labels
    }
    spec = {
      replicas = 1
      selector = { matchLabels = local.labels }
      strategy = { type = "Recreate" }
      template = {
        metadata = { labels = local.labels }
        spec     = local.workspace_pod_spec
      }
    }
  }
}
