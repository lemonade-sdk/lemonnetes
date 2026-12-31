#!/usr/bin/env bash
# The metric names every target Prometheus scrapes declares in its exposition's "# HELP" lines, one a line, read
# through the API server's proxy, so a name with no series still counts as one an exporter has. Usage: exposed-metrics.sh
set -euo pipefail

targets=$(kubectl get --raw "/api/v1/namespaces/monitoring/services/kube-prometheus-stack-prometheus:9090/proxy/api/v1/targets?state=active")
# A tab is whitespace to read, which would fold the empty fields together.
jq -r '.data.activeTargets[] | [.labels.namespace // "", .labels.pod // "", .labels.node // "", .scrapeUrl] | join("|")' <<< "$targets" |
  tr -d '\r' | sort -u | while IFS='|' read -r namespace pod node url; do
  scheme=${url%%://*}
  rest=${url#*://}
  port=${rest%%/*}
  port=${port##*:}
  path=/${rest#*/}
  if [ -n "$pod" ]; then
    raw=/api/v1/namespaces/$namespace/pods/$scheme:$pod:$port/proxy$path
  elif [ -n "$node" ]; then
    raw=/api/v1/nodes/$node/proxy$path
  else
    echo "exposed-metrics.sh: $url names no pod or node to reach it through" >&2
    continue
  fi
  kubectl get --raw "$raw" | sed -n 's/^# HELP \([^ ]*\) .*/\1/p' ||
    echo "exposed-metrics.sh: $raw didn't answer" >&2
done | sort -u
