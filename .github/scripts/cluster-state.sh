#!/usr/bin/env bash
set -uo pipefail

flavor=${1:?usage: cluster-state.sh k3s|kind|k0s|minikube|rke2|kubeadm|k3d|join|wsl|rancher-desktop}
temp=${RUNNER_TEMP:-$(mktemp -d)}
scripts=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

# Every l8s log on this runner, whole, in the job's log: by default l8s shows only its stages, and a failure the
# log's last 20 lines. On Windows, l8s keeps them in %LOCALAPPDATA%.
dirs=("${XDG_STATE_HOME:-$HOME/.local/state}/l8s/logs")
if [ -n "${LOCALAPPDATA:-}" ] && command -v cygpath > /dev/null; then dirs+=("$(cygpath -u "$LOCALAPPDATA")/l8s/logs"); fi
for dir in "${dirs[@]}"; do
  for log in "$dir"/*.log; do
    [ -f "$log" ] || continue
    echo "::group::l8s's log $log"
    cat "$log"
    echo "::endgroup::"
  done
done
# The join job runs l8s in its l8s-join-* containers, as alice or root, which keep their logs.
if [ "$flavor" = join ]; then
  for container in $(docker ps --format '{{.Names}}' --filter name=l8s-join-); do
    for log in $(docker exec "$container" sh -c 'ls /home/*/.local/state/l8s/logs/*.log /root/.local/state/l8s/logs/*.log 2> /dev/null'); do
      echo "::group::l8s's log $log in $container"
      docker exec "$container" cat "$log"
      echo "::endgroup::"
    done
  done
fi

# On the run's page, which anyone can read without signing in, unlike the log: the pods, the last events, the end of
# Lemonade's and the gateway's logs, and up to 3 pods that aren't Ready, within a step's 10 warnings.
pods=$(kubectl get pods -A -o wide --request-timeout=30s 2>&1)
tail -n +2 <<< "$pods" | bash "$scripts/annotate.sh" warning "Pods after the failure" "$(head -n 1 <<< "$pods")"
kubectl get events -A --sort-by=.lastTimestamp --request-timeout=30s 2>&1 | tail -n 30 |
  bash "$scripts/annotate.sh" warning "The cluster's last events"
for component in lemonade gateway; do
  name=Lemonade
  [ "$component" = lemonade ] || name='The gateway'
  for previous in false true; do
    log=$(kubectl -n lemonade logs -l "app.kubernetes.io/component=$component" --all-containers --prefix --tail=30 \
      --previous="$previous" --request-timeout=30s 2> /dev/null)
    if [ -n "$log" ]; then
      bash "$scripts/annotate.sh" warning "$name's $([ "$previous" = false ] || echo "previous containers' ")last 30 log lines" <<< "$log"
    fi
  done
done
kubectl get pods -A -o json --request-timeout=30s 2> /dev/null |
  jq -r '.items[] | select(.status.phase != "Succeeded")
    | select(any(.status.conditions[]?; .type == "Ready" and .status == "True") | not)
    | "\(.metadata.namespace) \(.metadata.name)"' |
  head -n 3 |
  while read -r namespace pod; do
    {
      kubectl -n "$namespace" logs "$pod" --all-containers --prefix --tail=20 --request-timeout=30s
      echo "Its last events:"
      kubectl -n "$namespace" get events --field-selector "involvedObject.name=$pod" --sort-by=.lastTimestamp --request-timeout=30s | tail -n 8
      echo "Its containers' states:"
      kubectl -n "$namespace" get pod "$pod" --request-timeout=30s \
        -o jsonpath='{range .status.initContainerStatuses[*]}{.name}: {.state}{"\n"}{end}{range .status.containerStatuses[*]}{.name}: {.state}{"\n"}{end}'
    } 2>&1 | bash "$scripts/annotate.sh" warning "$namespace/$pod isn't Ready"
  done

kubectl get nodes,pods,pvc,networkpolicies,events -A
kubectl -n lemonade describe pod,pvc
kubectl -n lemonade logs -l app.kubernetes.io/component=lemonade --all-containers --prefix --tail=200
kubectl -n lemonade logs -l app.kubernetes.io/component=lemonade --all-containers --prefix --tail=200 --previous
kubectl -n lemonade logs -l 'app.kubernetes.io/component in (download,scale)' --all-containers --prefix --tail=200
kubectl -n lemonade logs -l app.kubernetes.io/name=zot --prefix --tail=200
kubectl -n lemonade logs deploy/lemonade-gateway --tail=200
kubectl -n lemonade get modeldeployments.l8s.lemonade-server.ai,models.l8s.lemonade-server.ai,tools.l8s.lemonade-server.ai,users.l8s.lemonade-server.ai,sessions.l8s.lemonade-server.ai -o wide
kubectl -n lemonade logs deploy/lemonade-agentgateway --tail=200
kubectl -n lemonade logs deploy/lemonade-code-runner --tail=200
kubectl -n lemonade-sandboxes get sandboxclaims,sandboxes,pods -o wide
cat "$temp/port-forward.log"
cat "$temp/port-forward-gateway.log"
kubectl -n coder logs deploy/coder --tail=200
kubectl -n agents describe pods
kubectl -n open-webui describe pods
kubectl -n open-webui logs statefulset/open-webui --tail=200
for ns in $(kubectl get namespaces -o name | sed -n 's#^namespace/\(bp-.*\)#\1#p'); do
  kubectl -n "$ns" describe pods
  kubectl -n "$ns" logs -l app --all-containers --prefix --tail=200
done
cat .demo/port-forward.log
kubectl -n monitoring describe pods
cat "$temp/port-forward-perses.log"
case "$flavor" in
  k3s) sudo journalctl -u k3s --no-pager | tail -n 200 ;;
  kind) kind export logs "$temp/kind-logs" --name l8s && tail -n 200 "$temp"/kind-logs/*/kubelet.log ;;
  k0s) docker logs --tail 200 k0s ;;
  minikube) minikube logs --length 200 ;;
  rke2) sudo journalctl -u rke2-server --no-pager | tail -n 200 ;;
  kubeadm) sudo journalctl -u kubelet --no-pager | tail -n 200; kubectl -n kube-system logs ds/cilium --tail=200 ;;
  k3d) for node in k3d-l8s-server-0 k3d-l8s-agent-0 k3d-l8s-agent-1; do docker logs --tail 200 "$node"; done ;;
  join)
    docker exec l8s-join-server journalctl -u k3s --no-pager | tail -n 100
    for host in host-2 host-3 host-4 host-5; do docker exec "l8s-join-$host" journalctl -u k3s-agent --no-pager | tail -n 100; done
    ;;
  wsl)
    cat "$temp"/port-forward-{gateway,open-webui}.err.log
    wsl.exe --list --verbose
    # Windows' own memory, and the events it logs when it runs short or a VM stops: Hyper-V's compute service logs a
    # WSL VM's stop in its own log, not System.
    powershell.exe -NoProfile -Command 'Get-CimInstance Win32_OperatingSystem | Format-List FreePhysicalMemory, TotalVisibleMemorySize, FreeVirtualMemory; Get-WinEvent -FilterHashtable @{LogName = "System", "Microsoft-Windows-Hyper-V-Compute-Admin"; StartTime = (Get-Date).AddHours(-2)} -ErrorAction SilentlyContinue | Where-Object ProviderName -Match "Resource-Exhaustion|Hyper-V|Wsl" | Select-Object -First 20 | Format-List TimeCreated, ProviderName, Id, Message'
    # Git Bash rewrites a Linux path it passes to a Windows program, so this one goes through as written.
    MSYS_NO_PATHCONV=1 wsl.exe -d l8s -u root -e sh -c 'tail -n 200 /var/log/k3s.log; free -m; dmesg | tail -n 50'
    ;;
  rancher-desktop)
    tail -n 200 "$temp"/rd-logs/{k3s,background,wsl}.log "$LOCALAPPDATA"/rancher-desktop/logs/{k3s,background,wsl}.log \
      "$LOCALAPPDATA/l8s/rdctl-start.log" 2>&1 | bash "$scripts/redact-credentials.sh"
    ;;
esac
exit 0
