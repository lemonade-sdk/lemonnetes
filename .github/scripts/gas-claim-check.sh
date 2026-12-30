#!/usr/bin/env bash
# A claim, the GAS playbook's, hands a warm pod alice's agent: the pod gets her key and passes the GAS tests; then the
# claim's changed annotations, and its deletion, each end the key. Needs the chart installed with gas.pools, and alice.
set -euo pipefail

python3 .github/scripts/docs-blocks.py blocks docs/playbooks/agents-with-gas.md "## Warm pods for agents (proof of concept)" \
  "$RUNNER_TEMP/claim" --language yaml --containing 'kind: SandboxClaim' --count 1
claim=$(sed -n 's/^  name: //p' "$RUNNER_TEMP/claim/1.yaml" | head -n 1)
# Whether a Session issued to a warm pod exists.
held() { kubectl -n lemonade get sessions -o json | jq -e 'any(.items[]; .metadata.annotations["l8s.lemonade-server.ai/sandbox-pod-uid"])' >/dev/null; }
wait_for() {
  local want=$1 seconds=$2 start=$SECONDS
  until { [ "$want" = held ] && held; } || { [ "$want" = ended ] && ! held; }; do
    [ $((SECONDS - start)) -lt "$seconds" ] || { echo "no key $want within $seconds s"; return 1; }
    sleep 1
  done
  echo "key $want after $((SECONDS - start)) s"
}

kubectl -n lemonade wait --for=condition=Ready sandbox -l agents.x-k8s.io/warm-pool-sandbox --timeout=10m
kubectl apply -f "$RUNNER_TEMP/claim/1.yaml"
wait_for held 120
pod=$(kubectl -n lemonade get sandboxclaim "$claim" -o jsonpath='{.status.sandbox.name}')
GAS_SESSION=pod/$pod GAS_PODS=l8s.lemonade-server.ai/claimed=true python3 -m pytest tests/e2e/test_gas.py --backend cpu --model Qwen3-0.6B-GGUF
kubectl -n lemonade annotate sandboxclaim "$claim" --overwrite l8s.lemonade-server.ai/label=finance
wait_for ended 60
kubectl -n lemonade delete sandboxclaim "$claim"
kubectl -n lemonade wait --for=delete "pod/$pod" --timeout=2m
# The claim again, on the next warm pod, then deleted while its key works.
kubectl -n lemonade wait --for=condition=Ready sandbox -l agents.x-k8s.io/warm-pool-sandbox --timeout=10m
kubectl apply -f "$RUNNER_TEMP/claim/1.yaml"
wait_for held 120
kubectl -n lemonade delete sandboxclaim "$claim"
wait_for ended 60
