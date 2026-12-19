#!/usr/bin/env bash
# From a blueprint's app container, through its key sidecar: /m/MODEL/v1/models lists MODEL alone, and a path whose
# MODEL isn't a Lemonnetes model name (., .., or an encoded slash) isn't answered by the sidecar, but reaches the gateway
# as it is, which serves no such path. And the app container holds no key: no /etc/l8s-key, and no key in its environment.
set -euo pipefail

namespace=${1:?usage: key-sidecar-check.sh NAMESPACE DEPLOYMENT CONTAINER MODEL}
deployment=${2:?usage: key-sidecar-check.sh NAMESPACE DEPLOYMENT CONTAINER MODEL}
container=${3:?usage: key-sidecar-check.sh NAMESPACE DEPLOYMENT CONTAINER MODEL}
model=${4:?usage: key-sidecar-check.sh NAMESPACE DEPLOYMENT CONTAINER MODEL}
# http.client sends each path as written, with no normalization of . or .. segments.
kubectl -n "$namespace" exec "deploy/$deployment" -c "$container" -- python3 -I -c '
import http.client
import json
import sys

model = sys.argv[1]

def get(path):
    connection = http.client.HTTPConnection("127.0.0.1", 13309, timeout=30)
    connection.request("GET", path)
    response = connection.getresponse()
    return response.status, response.read().decode()

status, body = get(f"/m/{model}/v1/models")
assert status == 200 and [m["id"] for m in json.loads(body)["data"]] == [model], (status, body)
for path in ("/m/../v1/models", "/m/./v1/models", "/m/..%2Fv1/models", "/m/a%2Fb/v1/models", "/m/%2e%2e/v1/models"):
    status, body = get(path)
    assert status == 404 and "owned_by" not in body, (path, status, body)
print(f"the key sidecar lists {model} alone at /m/{model}/v1/models, and passes 5 malformed paths to the gateway, which answers 404")
' "$model"
kubectl -n "$namespace" exec "deploy/$deployment" -c "$container" -- test ! -e /etc/l8s-key ||
  { echo "the app container $container mounts /etc/l8s-key"; exit 1; }
key=$(kubectl -n "$namespace" get secret l8s-key -o go-template='{{.data.key | base64decode}}')
if grep -qF -- "$key" < <(kubectl -n "$namespace" exec "deploy/$deployment" -c "$container" -- cat /proc/1/environ | tr '\0' '\n'); then
  echo "the app container $container has the key in its environment"
  exit 1
fi
echo "the app container $container has no /etc/l8s-key, and no key in its environment"
