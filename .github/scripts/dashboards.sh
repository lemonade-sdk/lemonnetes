#!/usr/bin/env bash
# Install Prometheus and Perses with the dashboards playbook's commands, as written, and check
# that each of the dashboard's queries, as Perses loaded it, answers through Perses as its panel
# needs: data for a graph, one number for a stat, and one row reading None for a table of what's
# wrong. No query may fail.
set -euo pipefail

upgrade='l8s install --no-k3s --values deploy/monitoring/lemonnetes.yaml'
# The playbook's upgrade, with the build job's CLI and this pull request's chart in place of the release's.
if [ "$RUNNER_OS" = Windows ]; then
  # In Windows PowerShell: the playbook's PowerShell block for the charts, its upgrade, which runs in either shell, and
  # On Windows' list of the Prometheus Operator's CRDs.
  grep -qF "\`kubectl get crd -o name | Select-String monitoring.coreos.com\`" docs/playbooks/dashboards.md
  python .github/scripts/docs-blocks.py blocks docs/playbooks/dashboards.md "## Install Prometheus and Perses" "$RUNNER_TEMP/dashboards" --count 1
  python .github/scripts/docs-blocks.py block docs/playbooks/dashboards.md "## Install Prometheus and Perses" \
    "$RUNNER_TEMP/dashboards/upgrade.ps1" --containing 'l8s install --no-k3s --values deploy/monitoring/lemonnetes.yaml'
  python .github/scripts/docs-blocks.py wrap "$RUNNER_TEMP/dashboards.ps1" <<'EOF'
$env:Path = "$env:RUNNER_TEMP\bin;$env:Path"
. "$env:RUNNER_TEMP\dashboards\1.ps1"
. "$env:RUNNER_TEMP\dashboards\upgrade.ps1"
$listed = kubectl get crd -o name | Select-String monitoring.coreos.com
Write-Output $listed
if (-not ($listed -match '/podmonitors\.monitoring\.coreos\.com$')) { throw "Select-String doesn't list the PodMonitor CRD" }
EOF
  L8S_CHART=deploy/chart/lemonnetes powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$RUNNER_TEMP/dashboards.ps1"
else
  # The first block, the namespace a cluster enforcing restricted Pod Security needs, ran with the upgrade's monitor.
  python .github/scripts/docs-blocks.py blocks docs/playbooks/dashboards.md "## Install Prometheus and Perses" "$RUNNER_TEMP/dashboards" --language bash --count 4
  grep -qx 'kubectl create namespace monitoring' "$RUNNER_TEMP/dashboards/1.sh"
  cat "$RUNNER_TEMP"/dashboards/{2,3,4}.sh > "$RUNNER_TEMP/dashboards.sh"
  grep -qxF "$upgrade" "$RUNNER_TEMP/dashboards.sh"
  PATH="$RUNNER_TEMP/bin:$PATH" L8S_CHART=deploy/chart/lemonnetes bash -e "$RUNNER_TEMP/dashboards.sh"
fi
kubectl -n monitoring wait --for=create statefulset/prometheus-kube-prometheus-stack-prometheus --timeout=3m
kubectl -n monitoring rollout status statefulset/prometheus-kube-prometheus-stack-prometheus --timeout=5m
kubectl -n monitoring rollout status statefulset/perses --timeout=5m
kubectl -n monitoring rollout status daemonset/kube-prometheus-stack-prometheus-node-exporter --timeout=5m
python .github/scripts/docs-blocks.py blocks docs/playbooks/dashboards.md "## Open it" "$RUNNER_TEMP/open-it" --language bash --containing 'svc/perses' --count 1
bash "$RUNNER_TEMP/open-it/1.sh" >"$RUNNER_TEMP/port-forward-perses.log" 2>&1 &
perses_forward=$!
perses=http://localhost:8081
# Each wait for Perses stops at once if its port-forward ended, which no retry brings back.
wait_for_perses() {
  kill -0 "$perses_forward" 2>/dev/null ||
    { echo "Perses's port-forward ended, so nothing answers on $perses:"; cat "$RUNNER_TEMP/port-forward-perses.log"; exit 1; }
  sleep 5
}

for _ in $(seq 60); do
  curl -fs -o "$RUNNER_TEMP/dashboard.json" "$perses/api/v1/projects/lemonnetes/dashboards/lemonnetes" && break
  wait_for_perses
done
for _ in $(seq 60); do
  curl -fs -o "$RUNNER_TEMP/demo.json" "$perses/api/v1/projects/lemonnetes/dashboards/demo" && break
  wait_for_perses
done
# The demo shows the dashboard's own panels, so the checks below cover its queries.
jq -e --slurpfile main "$RUNNER_TEMP/dashboard.json" \
  '(.spec.panels | length > 0) and (.spec.panels | to_entries | all(.value == $main[0].spec.panels[.key]))' "$RUNNER_TEMP/demo.json" >/dev/null
jq -r '.spec.panels | to_entries[] | .key as $panel | .value.spec.plugin.kind as $kind | .value.spec.queries[] | "\($panel)\t\($kind)\t\(.spec.plugin.spec.query)"' \
  "$RUNNER_TEMP/dashboard.json" | tr -d '\r' > "$RUNNER_TEMP/queries.tsv"
[ "$(grep -c . "$RUNNER_TEMP/queries.tsv")" = "$(grep -cE '^ *(- )?query:' deploy/chart/lemonnetes/files/dashboard.yaml)" ]
# A query that reads the View is checked once for each of its values.
jq -r '.spec.variables[] | select(.spec.name == "view") | .spec.plugin.spec.values[].value' "$RUNNER_TEMP/dashboard.json" |
  tr -d '\r' > "$RUNNER_TEMP/views.txt"
[ "$(grep -c . "$RUNNER_TEMP/views.txt")" = 5 ]
while IFS=$'\t' read -r panel kind query; do
  if [[ $query == *"\$view"* ]]; then
    while read -r view; do
      printf '%s\t%s\t%s\n' "$panel" "$kind" "${query//\$view/$view}"
    done < "$RUNNER_TEMP/views.txt"
  else
    printf '%s\t%s\t%s\n' "$panel" "$kind" "$query"
  fi
done < "$RUNNER_TEMP/queries.tsv" > "$RUNNER_TEMP/checks.tsv"
prometheus=$perses/proxy/globaldatasources/prometheus/api/v1

# The playbook's upgrade starts a new Lemonade, whose own metrics start empty until its next answer: one short chat
# completion on each engine fills them, as a person's first request would. A second, once Prometheus holds llama.cpp's
# counters, makes them rise, which the speed panels' rates need.
kubectl -n lemonade rollout status deploy/lemonade --timeout=15m
key=$(kubectl -n lemonade get secret lemonade-api-key -o jsonpath='{.data.api-key}' | base64 -d)
kubectl -n lemonade port-forward deploy/lemonade 13398:13305 >"$RUNNER_TEMP/port-forward-lemonade.log" 2>&1 &
forward=$!
curl -sf --retry 60 --retry-delay 1 --retry-all-errors -o /dev/null http://localhost:13398/live
for prompt in hi bye; do
  if [ "$prompt" = bye ]; then
    for _ in $(seq 60); do
      curl -fsS --data-urlencode 'query=count(lemonade_llamacpp_prompt_tokens_total)' "$prometheus/query" |
        jq -e '.data.result | length == 1' >/dev/null && break
      wait_for_perses
    done
  fi
  for engine in $(kubectl -n lemonade get modeldeployments -o jsonpath='{.items[*].metadata.name}'); do
    printf 'Authorization: Bearer %s\n' "$key" | curl -fsS -o /dev/null --max-time 600 -H @- -H 'Content-Type: application/json' \
      -d "{\"model\": \"user.$engine\", \"max_tokens\": 8, \"messages\": [{\"role\": \"user\", \"content\": \"Say $prompt.\"}]}" \
      http://localhost:13398/v1/chat/completions
  done
done
kill "$forward"

# The tables of what's wrong hold one row reading None on a healthy cluster, as CI's is once the stack is up.
healthy='^(nodes-not-ready|engines-not-ready|pods-not-ready)$'
# A runner has no AMD GPU, so node-exporter's drm collector and Lemonade find none to report, and no sensors for
# hwmon's; whether a container restarted within the hour depends on the run; and with no request since Prometheus
# started, as in CI, a percentile or a share of requests has nothing to divide.
any='node_drm_|node_hwmon_|kube_pod_container_status_restarts_total|histogram_quantile|lemonade_model_cache_tokens_total'

# Every name a target's exposition declares. Prometheus 3.17 keeps no metadata for a family without series where a
# scrape relabels metrics, as kube-state-metrics' does, so a family such as kube_job_failed, before any Job fails, is
# known only from its exporter.
bash .github/scripts/exposed-metrics.sh > "$RUNNER_TEMP/exposed.txt"
# A metric Prometheus has metadata or a series for in the last day, or one an exporter declares, tried this many times.
known_metric() {
  local metric=$1 tries=$2 name
  for _ in $(seq "$tries"); do
    for name in "$metric" "$(sed -E 's/_(bucket|count|sum|total)$//' <<< "$metric")"; do
      curl -fsS -G --data-urlencode "metric=$name" "$prometheus/metadata" | jq -e '.data | length > 0' >/dev/null && return
      grep -qxF "$name" "$RUNNER_TEMP/exposed.txt" && return
    done
    # Or it was stored within a day, as a held value's metric is while its engine isn't loaded.
    curl -fsS -G --data-urlencode "match[]={__name__=\"$metric\"}" --data-urlencode "start=$(($(date +%s) - 86400))" \
      "$prometheus/series" | jq -e '.data | length > 0' >/dev/null && return
    wait_for_perses
  done
  return 1
}
# The check itself: a declared family with no series here passes, and a misspelling of it doesn't.
known_metric kube_job_failed 60 || { echo "known_metric: kube_job_failed, which kube-state-metrics declares, isn't known"; exit 1; }
! known_metric kube_job_faild 1 || { echo "known_metric: kube_job_faild, a misspelling, is known"; exit 1; }

while IFS=$'\t' read -r panel kind query; do
  found=
  # Every metric a query reads must be one Prometheus or an exporter knows, so an empty answer can't hide a misspelling.
  if ! [[ $query =~ node_drm_|node_hwmon_ ]]; then
    { grep -oE '\b((kube|node|l8s|lemonade|container)_[A-Za-z0-9_]+|l8s:[A-Za-z0-9_:]+)' <<< "$query" || true; } |
      sort -u > "$RUNNER_TEMP/metrics.txt"
    while read -r metric; do
      known_metric "$metric" 60 || { echo "$panel: Prometheus knows no metric $metric"; exit 1; }
    done < "$RUNNER_TEMP/metrics.txt"
  fi
  answered=false
  for _ in $(seq 60); do
    answer=$(curl -fsS --data-urlencode "query=${query//\$__rate_interval/1m}" "$prometheus/query") || answer='{}'
    if jq -e '.status == "success"' <<< "$answer" >/dev/null; then
      found=$(jq '.data.result | length' <<< "$answer" | tr -d '\r')
      if [[ $panel =~ $healthy ]]; then
        jq -e '.data.result | length == 1 and (.[0].metric | to_entries | any(.value | startswith("None")))' <<< "$answer" >/dev/null &&
          answered=true
      elif [ "$kind" = StatChart ]; then
        # A stat shows one number per query.
        [ "$found" = 1 ] && answered=true
      elif [ "$found" -gt 0 ] || [[ $query =~ $any ]]; then
        answered=true
      fi
      [ "$answered" = true ] && break
    fi
    wait_for_perses
  done
  if [ "$answered" != true ]; then
    echo "$panel: ${found:-no} series, not the shape its panel needs, for $query"
    exit 1
  fi
  echo "$panel: $found series for $query"
done < "$RUNNER_TEMP/checks.tsv"

# cAdvisor is scraped, every pod in the namespaces it keeps has a scope, and no workspace's, sandbox's, or Open WebUI's
# pod name was stored.
for _ in $(seq 60); do
  answer=$(curl -fsS --data-urlencode 'query=count(container_memory_working_set_bytes{namespace="monitoring"})' "$prometheus/query") || answer='{}'
  jq -e '.data.result | length == 1' <<< "$answer" >/dev/null && break
  wait_for_perses
done
jq -e '.data.result | length == 1' <<< "$answer" >/dev/null || { echo "no pod's memory from cAdvisor"; exit 1; }
for check in 'container_memory_working_set_bytes{scope=""} unless on (uid) l8s:pod_scope' \
  'container_memory_working_set_bytes{namespace=~"agents|lemonade-sandboxes|open-webui.*", pod!=""}'; do
  for _ in $(seq 60); do
    answer=$(curl -fsS --data-urlencode "query=$check" "$prometheus/query") || answer='{}'
    jq -e '.status == "success" and (.data.result | length == 0)' <<< "$answer" >/dev/null && break
    wait_for_perses
  done
  jq -e '.status == "success" and (.data.result | length == 0)' <<< "$answer" >/dev/null ||
    { echo "$(jq '.data.result | length' <<< "$answer") series for $check"; exit 1; }
done
# In the namespaces whose names can name a person, every stored series carries only these labels: no pod, owner, or
# Job name.
allowed='__name__ namespace uid scope node job instance endpoint service container label_app_kubernetes_io_name label_app_kubernetes_io_component label_l8s_lemonade_server_ai_claimed'
names=$(curl -fsS -G --data-urlencode 'match[]={namespace=~"agents|lemonade-sandboxes|open-webui.*"}' \
  --data-urlencode "start=$(($(date +%s) - 3600))" "$prometheus/series" | jq -r '[.data[] | keys[]] | unique | .[]' | tr -d '\r')
for name in $names; do
  [[ " $allowed " == *" $name "* ]] || { echo "a series in a person's namespace has the label $name"; exit 1; }
done
# A pod in agents, the agents playbook's demo's workspace or, in a job without the demo, a stand-in, counts as agents' work.
[ -n "$(kubectl -n agents get pods -o name)" ]
for _ in $(seq 60); do
  answer=$(curl -fsS --data-urlencode 'query=count(container_memory_working_set_bytes{namespace="agents", scope="agents-supervised"})' "$prometheus/query") || answer='{}'
  jq -e '.data.result | length == 1' <<< "$answer" >/dev/null && break
  wait_for_perses
done
jq -e '.data.result | length == 1' <<< "$answer" >/dev/null || { echo "no workspace counted as agents' work"; exit 1; }

# What each graph shows's port-forward reaches Prometheus, which lists exactly the alerts its list names.
python .github/scripts/docs-blocks.py blocks docs/playbooks/dashboards.md "## What each graph shows" "$RUNNER_TEMP/alerts" --language bash --count 1
bash "$RUNNER_TEMP/alerts/1.sh" >"$RUNNER_TEMP/port-forward-prometheus.log" 2>&1 &
prometheus_forward=$!
documented=$(tr -d '\r' < docs/playbooks/dashboards.md | sed -n 's/^- \*\*.\(L8s[A-Za-z]*\).:\*\*.*/\1/p' | sort)
listed=$(curl -fsS --retry 30 --retry-delay 2 --retry-all-errors 'http://localhost:9090/api/v1/rules?type=alert' |
  jq -r '.data.groups[].rules[].name' | tr -d '\r' | grep '^L8s' | sort -u)
echo "Prometheus lists these alerts: $(tr "\n" " " <<< "$listed")"
[ -n "$documented" ]
[ "$documented" = "$listed" ] || { echo "the playbook's alerts, $(tr "\n" " " <<< "$documented"), differ from Prometheus's"; exit 1; }
# The port-forwards hold the step's output open until they end.
pkill -P "$perses_forward" || true
pkill -P "$prometheus_forward" || true

# On Linux, Remove it as written, with this pull request's chart in place of the release's.
if [ "$RUNNER_OS" != Windows ]; then
  python .github/scripts/docs-blocks.py blocks docs/playbooks/dashboards.md "## Remove it" "$RUNNER_TEMP/remove" --language yaml --count 1
  python .github/scripts/docs-blocks.py blocks docs/playbooks/dashboards.md "## Remove it" "$RUNNER_TEMP/remove" --language bash --count 4
  cp "$RUNNER_TEMP/remove/1.yaml" metrics-off.yaml
  PATH="$RUNNER_TEMP/bin:$PATH" L8S_CHART=deploy/chart/lemonnetes bash -euo pipefail "$RUNNER_TEMP/remove/1.sh"
  left=$(bash -euo pipefail "$RUNNER_TEMP/remove/2.sh")
  echo "$left"
  [ "$(sed 1d <<< "$left" | awk '{print $1}')" = configmap/kube-root-ca.crt ]
  bash -euo pipefail "$RUNNER_TEMP/remove/3.sh"
  [ -z "$(kubectl get namespace monitoring --ignore-not-found -o name)" ]
  crds=$(bash -euo pipefail "$RUNNER_TEMP/remove/4.sh")
  echo "The Prometheus Operator's CRDs, and the objects of their kinds, left: $(tr "\n" " " <<< "$crds")"
  grep -qx 'customresourcedefinition.apiextensions.k8s.io/podmonitors.monitoring.coreos.com' <<< "$crds"
  # No object of the CRDs' kinds is left, so the playbook's next step removes them.
  [ -z "$(grep -v '^customresourcedefinition\.' <<< "$crds" || true)" ]
  [ -z "$(kubectl -n lemonade get podmonitor,prometheusrule -o name)" ]
fi
