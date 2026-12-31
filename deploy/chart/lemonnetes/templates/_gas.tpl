{{- /* Under gas.shape perAgent, the three Unix sockets between GAS's gateway and broker and its sandbox helper cross
from the agent's governance pod to its sandbox pod through ghostunnel, mutual TLS, each end pinned to the other's
name. Each end makes or opens its socket where GAS's own service would, as the account and socket group GAS's checks
expect: the helper checks that its control socket's caller is the gateway's account and its broker's is the
broker's. Arguments: root, gas, name, and side, governance or sandbox. */}}
{{- /* Pinned to a host by its Node's name: a kubelet may set its own kubernetes.io/hostname label to another
host's. Argument: the host. */}}
{{- define "l8s.gasPin" -}}
affinity:
  nodeAffinity:
    requiredDuringSchedulingIgnoredDuringExecution:
      nodeSelectorTerms:
        - matchFields:
            - {key: metadata.name, operator: In, values: [{{ . | quote }}]}
{{- end }}

{{- /* GAS's PriorityClass, if gas.priority sets one. Argument: the chart's root. */}}
{{- define "l8s.gasPriorityClass" -}}
{{- if .Values.gas.priority }}
priorityClassName: {{ printf "%s-gas-%d" (include "l8s.clusterName" .) (int .Values.gas.priority) }}
{{- end }}
{{- end }}

{{- define "l8s.gasTunnels" -}}
{{- $root := .root }}
{{- $ns := $root.Release.Namespace }}
{{- $governance := printf "%s-governance.%s.svc" .name $ns }}
{{- $sandbox := printf "%s-sandbox.%s.svc" .name $ns }}
{{- $tunnels := list }}
{{- if eq .side "governance" }}
{{- $tunnels = list
  (dict "name" "tunnel-control" "dir" "sandbox" "uid" 64011 "gid" 64020 "args" (printf "client --listen unix:/run/gas/sandbox/helper.sock --target %s:13601 --verify-dns %s" $sandbox $sandbox))
  (dict "name" "tunnel-broker" "dir" "broker" "uid" 64011 "gid" 64022 "port" 13602 "args" (printf "server --listen 0.0.0.0:13602 --target unix:/run/gas/broker/helper.sock --allow-dns %s" $sandbox))
  (dict "name" "tunnel-channel" "dir" "channel" "uid" 64011 "gid" 64025 "port" 13603 "args" (printf "server --listen 0.0.0.0:13603 --target unix:/run/gas/channel/http.sock --allow-dns %s" $sandbox)) }}
{{- else }}
{{- $tunnels = list
  (dict "name" "tunnel-control" "dir" "sandbox" "uid" 64013 "gid" 64020 "port" 13601 "args" (printf "server --listen 0.0.0.0:13601 --target unix:/run/gas/sandbox/helper.sock --allow-dns %s" $governance))
  (dict "name" "tunnel-broker" "dir" "broker" "uid" 64010 "gid" 64022 "args" (printf "client --listen unix:/run/gas/broker/helper.sock --target %s:13602 --verify-dns %s" $governance $governance))
  (dict "name" "tunnel-channel" "dir" "channel" "uid" 64013 "gid" 64025 "args" (printf "client --listen unix:/run/gas/channel/http.sock --target %s:13603 --verify-dns %s" $governance $governance)) }}
{{- end }}
{{- range $tunnels }}
- name: {{ .name }}
  image: {{ $.gas.tunnel.image }}
  # A socket it makes is its socket group's, open to that group alone; ghostunnel has no umask setting. GAS's client
  # ends its writing after an archive and then waits for the helper's answer, which the close timeout leaves room for.
  command: ["/bin/sh", "-c"]
  args:
    - umask 0007 && exec ghostunnel {{ .args }} --cert /etc/tunnel/tls.crt --key /etc/tunnel/tls.key --cacert /etc/tunnel/ca.crt --close-timeout 10m
  {{- with .port }}
  ports:
    - {name: {{ $.side | trunc 3 }}-{{ . }}, containerPort: {{ . }}}
  {{- end }}
  securityContext:
    runAsUser: {{ .uid }}
    runAsGroup: {{ .gid }}
    {{- include "l8s.containerSecurityContext" $root | nindent 4 }}
  resources:
    requests:
      cpu: 10m
      memory: 16Mi
    limits:
      memory: 64Mi
  volumeMounts:
    - {name: run, mountPath: /run/gas/{{ .dir }}, subPath: {{ .dir }}}
    - {name: tunnel, mountPath: /etc/tunnel, readOnly: true}
{{- end }}
{{- end }}

{{- /* GAS's own sandbox helper, booting the session's microVM, which is its child: so the pod is charged for its
memory, and asks for /dev/kvm from the device plugin. Arguments: root, gas, and agent. */}}
{{- define "l8s.gasHelper" -}}
- name: sandbox
  image: {{ .gas.image }}
  restartPolicy: Always
  command: ["/opt/gas/bin/sandbox-helper", "--config", "/etc/gas/sandbox-helper.json"]
  # Ready once its microVM template is built and its control socket is there.
  startupProbe:
    exec:
      command: [test, -S, /run/gas/sandbox/helper.sock]
    periodSeconds: 1
    failureThreshold: 300
  env:
    - {name: RUST_LOG, value: info}
  securityContext:
    runAsUser: 64011
    runAsGroup: 64011
    {{- include "l8s.containerSecurityContext" .root | nindent 4 }}
  resources:
    requests:
      cpu: {{ .agent.vcpus | quote }}
      memory: {{ printf "%dMi" (add (int .agent.memoryMiB) 256) }}
      {{ .gas.kvmResource }}: "1"
    limits:
      memory: {{ printf "%dMi" (add (int .agent.memoryMiB) 512) }}
      {{ .gas.kvmResource }}: "1"
  volumeMounts:
    {{- range list "sandbox" "broker" "channel" }}
    - {name: run, mountPath: /run/gas/{{ . }}, subPath: {{ . }}}
    {{- end }}
    - {name: sandbox, mountPath: /var/lib/gas-sandbox}
    - {name: config, mountPath: /etc/gas/sandbox-helper.json, subPath: sandbox-helper.json, readOnly: true}
    - {name: tmp, mountPath: /tmp}
{{- end }}

{{- /* GAS's runtime and state directories, each its service's own and closed to the others, as GAS checks and its
installer makes them; volumes come up open to all, and only an account can make a directory its own. pod: gas, the
pod with GAS's broker and gateway, or sandbox, the perAgent sandbox pod. Arguments: root, gas, and pod. */}}
{{- define "l8s.gasDirs" -}}
{{- $dirs := list
  (dict "name" "broker" "uid" 64010 "script" "install -d -m 0755 /v/run/broker && install -d -m 0700 /v/run/broker-secrets /v/ledger/ledger && printf 'held by the host signer' > /v/run/broker-secrets/ledger-key.auth && chmod 0600 /v/run/broker-secrets/ledger-key.auth")
  (dict "name" "sandbox" "uid" 64011 "script" "install -d -m 0711 /v/run/sandbox")
  (dict "name" "gateway" "uid" 64013 "script" "install -d -m 0711 /v/run/session /v/run/channel && install -d -m 0700 /v/state/gateway /v/state/secrets && install -m 0600 /v/tokens/mcp-token /v/tokens/defenseclaw-token /v/state/secrets/") }}
{{- if eq .pod "sandbox" }}
{{- $dirs = list
  (dict "name" "broker" "uid" 64010 "script" "install -d -m 0755 /v/run/broker")
  (dict "name" "sandbox" "uid" 64011 "script" "install -d -m 0711 /v/run/sandbox")
  (dict "name" "gateway" "uid" 64013 "script" "install -d -m 0711 /v/run/channel") }}
{{- end }}
{{- range $dirs }}
- name: dirs-{{ .name }}
  image: {{ $.gas.image }}
  command: ["/bin/sh", "-c", {{ .script | quote }}]
  securityContext:
    runAsUser: {{ .uid }}
    runAsGroup: {{ .uid }}
    {{- include "l8s.containerSecurityContext" $.root | nindent 4 }}
  resources:
    requests:
      cpu: 10m
      memory: 16Mi
    limits:
      memory: 64Mi
  volumeMounts:
    - {name: run, mountPath: /v/run}
    {{- if and (eq $.pod "gas") (eq .name "broker") }}
    - {name: ledger, mountPath: /v/ledger}
    {{- end }}
    {{- if and (eq $.pod "gas") (eq .name "gateway") }}
    - {name: state, mountPath: /v/state}
    - {name: tokens, mountPath: /v/tokens, readOnly: true}
    {{- end }}
{{- end }}
{{- end }}
