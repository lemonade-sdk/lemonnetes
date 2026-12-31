#!/usr/bin/env bash
# Checks, against the API server, the sessions policy's exception for GAS's warm pools: the gateway's ServiceAccount
# may create a Session only of class agent, naming a sandbox pod and claim, for at most an hour; anyone else in its
# Role, and every Session missing one of those, is refused. Server-side dry runs, so nothing is kept.
# Usage: gas-sessions-policy.sh NAMESPACE RELEASE USER, with the chart installed with gas.pools and USER a User there.
set -euo pipefail

namespace=${1:?usage: gas-sessions-policy.sh NAMESPACE RELEASE USER}
release=${2:?usage: gas-sessions-policy.sh NAMESPACE RELEASE USER}
user=${3:?usage: gas-sessions-policy.sh NAMESPACE RELEASE USER}
gateway=system:serviceaccount:$namespace:$release-gateway
other=system:serviceaccount:$namespace:gas-policy-check
uid=$(kubectl -n "$namespace" get user "$user" -o jsonpath='{.metadata.uid}')
after() { date -u -d "+$1" +%Y-%m-%dT%H:%M:%SZ; }

# A Session, as the gateway issues one, with what each case changes.
session() {
  local class=$1 expires=$2 annotations=$3
  cat <<YAML
apiVersion: l8s.lemonade-server.ai/v1alpha1
kind: Session
metadata:
  name: $(openssl rand -hex 32)
  annotations: {$annotations}
  ownerReferences: [{apiVersion: l8s.lemonade-server.ai/v1alpha1, kind: User, name: $user, uid: $uid}]
spec: {label: [], expirationTime: "$expires"${class:+, class: $class}}
YAML
}
both='l8s.lemonade-server.ai/sandbox-pod-uid: p, l8s.lemonade-server.ai/sandbox-claim-uid: c'

# Another account with the gateway's rights to Sessions, so only the policy can refuse it.
kubectl -n "$namespace" create serviceaccount gas-policy-check --dry-run=client -o yaml | kubectl apply -f - >/dev/null
kubectl -n "$namespace" create rolebinding gas-policy-check --role="$release-gateway-sandbox-keys" \
  --serviceaccount="$namespace:gas-policy-check" --dry-run=client -o yaml | kubectl apply -f - >/dev/null
trap 'kubectl -n "$namespace" delete rolebinding/gas-policy-check serviceaccount/gas-policy-check --ignore-not-found >/dev/null' EXIT

# Each case's Session comes in on check's stdin by redirection, not a pipe, so check runs in this shell and its
# failures reach the exit status.
failed=0
check() {
  local want=$1 as=$2 what=$3 said got
  if said=$(kubectl -n "$namespace" create --dry-run=server --as="$as" -f - 2>&1); then
    got=admitted
  elif grep -q 'only l8s:operators create sessions' <<< "$said"; then
    got=refused
  else
    got="refused for another reason ($said)"
  fi
  echo "$got, $([ "$got" = "$want" ] && echo "as it should be" || echo "not $want"): $what"
  [ "$got" = "$want" ] || failed=1
}
check admitted "$gateway" "the gateway's agent Session naming its pod and claim, for 59 minutes" < <(session agent "$(after '59 minutes')" "$both")
check refused "$other" "another account's, with the gateway's rights" < <(session agent "$(after '59 minutes')" "$both")
check refused "$gateway" "one naming no pod" < <(session agent "$(after '59 minutes')" 'l8s.lemonade-server.ai/sandbox-claim-uid: c')
check refused "$gateway" "one naming no claim" < <(session agent "$(after '59 minutes')" 'l8s.lemonade-server.ai/sandbox-pod-uid: p')
check refused "$gateway" "one of class background" < <(session background "$(after '59 minutes')" "$both")
check refused "$gateway" "one of no class, so interactive" < <(session "" "$(after '59 minutes')" "$both")
check refused "$gateway" "one lasting past an hour" < <(session agent "$(after '61 minutes')" "$both")
exit "$failed"
