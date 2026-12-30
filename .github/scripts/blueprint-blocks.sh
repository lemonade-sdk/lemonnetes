#!/usr/bin/env bash
# shellcheck disable=SC2016 # PowerShell's and the playbooks' own $ lines, written as they read.
# Write a blueprint playbook's bash and PowerShell blocks, and the README's shared ones, as docs-blocks.py extracts
# them, under OUT/<part>-<language>, and list each as "script: file:line" in OUT/index. The parts run in this order:
# install, whose first block names the namespace, then setup, the README's; load, the README's kind line, after each
# step that builds an image; run, the playbook's own sections; and remove. Each call is literal, as docs-blocks.py's
# check reads it.
set -euo pipefail

name=${1:?usage: blueprint-blocks.sh BLUEPRINT OUT}
out=${2:?usage: blueprint-blocks.sh BLUEPRINT OUT}
mkdir -p "$out"
{
  python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/README.md "## Set up a namespace" "$out/setup-bash" --language bash --count 2
  python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/README.md "## Build a blueprint's image" "$out/load-bash" --language bash --containing 'kind load image-archive' --count 1
  case $name in
    chat) ;;
    *) python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/README.md "## Remove a blueprint" "$out/remove-bash" --language bash --containing 'kubectl delete namespace' --count 1 ;;
  esac
  case $name in
    agentic-rag)
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/agentic-rag.md "## Install it" "$out/install-bash" --language bash --count 3
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/agentic-rag.md "## Install it" "$out/install-powershell" --language powershell --count 1
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/agentic-rag.md "## Ask a question" "$out/run-bash" --language bash --count 2
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/agentic-rag.md "## Ask a question" "$out/run-powershell" --language powershell --count 1
      ;;
    agentic-testing)
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/agentic-testing.md "## Install it" "$out/install-bash" --language bash --count 4
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/agentic-testing.md "## Install it" "$out/install-powershell" --language powershell --count 2
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/agentic-testing.md "## Run a test" "$out/run-bash" --language bash --count 2
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/agentic-testing.md "## Run a test" "$out/run-powershell" --language powershell --count 1
      ;;
    agentic-translation)
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/agentic-translation.md "## Install it" "$out/install-bash" --language bash --count 4
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/agentic-translation.md "## Install it" "$out/install-powershell" --language powershell --count 2
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/agentic-translation.md "## Translate a text" "$out/run-bash" --language bash --count 2
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/agentic-translation.md "## Translate a text" "$out/run-powershell" --language powershell --count 1
      ;;
    ai-report-generator)
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/ai-report-generator.md "## Install it" "$out/install-bash" --language bash --count 3
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/ai-report-generator.md "## Install it" "$out/install-powershell" --language powershell --count 1
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/ai-report-generator.md "## Write a report" "$out/run-bash" --language bash --count 2
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/ai-report-generator.md "## Write a report" "$out/run-powershell" --language powershell --count 1
      ;;
    autogen-studio)
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/autogen-studio.md "## Install it" "$out/install-bash" --language bash --count 4
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/autogen-studio.md "## Install it" "$out/install-powershell" --language powershell --count 2
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/autogen-studio.md "## Run a team" "$out/run-bash" --language bash --count 2
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/autogen-studio.md "## Run a team" "$out/run-powershell" --language powershell --count 1
      ;;
    chat)
      # The job gives the first password and keeps the key, in place of a person typing and reading them.
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/chat.md "## Install it" "$out/install-bash" --language bash --count 6
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/chat.md "## Install it" "$out/install-powershell" --language powershell --count 2
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/chat.md "## Add people" "$out/run1-bash" --language bash --count 1 --replace "read -rsp \"alice's first password: \" password && echo" 'password=$CHAT_PASSWORD'
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/chat.md "## Add people" "$out/run1-powershell" --language powershell --count 1 --replace "[Net.NetworkCredential]::new(\"\", (Read-Host \"alice's first password\" -AsSecureString)).Password" '$env:CHAT_PASSWORD'
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/chat.md "## Give each person their key" "$out/run2-bash" --language bash --count 1 --replace 'l8s key create --user alice --label finance --expires 30d --print' 'key=$(l8s key create --user alice --label finance --expires 30d --print)'
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/chat.md "## Reach it" "$out/run3-bash" --language bash --containing 'port-forward' --count 1
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/chat.md "## Check it from the shell" "$out/run4-bash" --language bash --count 1
      # Replacing the certificate restarts Envoy, which ends the port-forward, so it runs after the check.
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/chat.md "## Reach it" "$out/run5-bash" --language bash --containing 'rollout restart' --count 1
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/chat.md "## Remove it" "$out/remove-bash" --language bash --count 1
      ;;
    clinical-diagnostic-assistant)
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/clinical-diagnostic-assistant.md "## Install it" "$out/install-bash" --language bash --count 6
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/clinical-diagnostic-assistant.md "## Install it" "$out/install-powershell" --language powershell --count 2
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/clinical-diagnostic-assistant.md "## Analyze a note" "$out/run-bash" --language bash --count 2
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/clinical-diagnostic-assistant.md "## Analyze a note" "$out/run-powershell" --language powershell --count 1
      ;;
    deskside-secure-agent-gateway)
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/deskside-secure-agent-gateway.md "## Install it" "$out/install-bash" --language bash --count 3
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/deskside-secure-agent-gateway.md "## Install it" "$out/install-powershell" --language powershell --count 2
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/deskside-secure-agent-gateway.md "## Run an agent" "$out/run-bash" --language bash --count 6
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/deskside-secure-agent-gateway.md "## Run an agent" "$out/run-powershell" --language powershell --count 6
      ;;
    financial-stock-intelligence)
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/financial-stock-intelligence.md "## Install it" "$out/install-bash" --language bash --count 4
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/financial-stock-intelligence.md "## Install it" "$out/install-powershell" --language powershell --count 2
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/financial-stock-intelligence.md "## Run an analysis" "$out/run-bash" --language bash --count 2
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/financial-stock-intelligence.md "## Run an analysis" "$out/run-powershell" --language powershell --count 1
      ;;
    mri-analysis)
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/mri-analysis.md "## Install it" "$out/install-bash" --language bash --count 3
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/mri-analysis.md "## Install it" "$out/install-powershell" --language powershell --count 1
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/mri-analysis.md "## Analyze a scan" "$out/run-bash" --language bash --count 2
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/mri-analysis.md "## Analyze a scan" "$out/run-powershell" --language powershell --count 1
      ;;
    pdf-to-podcast)
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/pdf-to-podcast.md "## Install it" "$out/install-bash" --language bash --count 5
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/pdf-to-podcast.md "## Install it" "$out/install-powershell" --language powershell --count 2
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/pdf-to-podcast.md "## Make a podcast" "$out/run-bash" --language bash --count 3
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/pdf-to-podcast.md "## Make a podcast" "$out/run-powershell" --language powershell --count 1
      ;;
    preventative-healthcare)
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/preventative-healthcare.md "## Install it" "$out/install-bash" --language bash --count 3
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/preventative-healthcare.md "## Install it" "$out/install-powershell" --language powershell --count 1
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/preventative-healthcare.md "## Run a campaign" "$out/run-bash" --language bash --count 2
      python3 .github/scripts/docs-blocks.py blocks docs/playbooks/blueprints/preventative-healthcare.md "## Run a campaign" "$out/run-powershell" --language powershell --count 1
      ;;
    *)
      echo "blueprint-blocks.sh: no playbook named $name" >&2
      exit 2
      ;;
  esac
} > "$out/index"
