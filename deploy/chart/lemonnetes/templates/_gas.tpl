{{- /* Under gas.shape perAgent, the three Unix sockets between GAS's gateway and broker and its sandbox helper cross
from the agent's governance pod to its sandbox pod through ghostunnel, mutual TLS, each end pinned to the other's
name. GAS checks only the uid at the other end of a socket, so each tunnel end that GAS connects to, or that
connects to GAS, runs as the uid GAS expects: 64013, the gateway's, toward the helper's control socket; 64010, the
broker's, as the helper's broker. Arguments: root, gas, name, and side, governance or sandbox. */}}
{{- define "l8s.gasTunnels" -}}
{{- $root := .root }}
{{- $ns := $root.Release.Namespace }}
{{- $governance := printf "%s-governance.%s.svc" .name $ns }}
{{- $sandbox := printf "%s-sandbox.%s.svc" .name $ns }}
{{- $tunnels := list }}
{{- if eq .side "governance" }}
{{- $tunnels = list
  (dict "name" "tunnel-control" "uid" 64013 "args" (printf "client --listen unix:/run/gas/sandbox-helper.sock --target %s:13601 --verify-dns %s" $sandbox $sandbox))
  (dict "name" "tunnel-broker" "uid" 64010 "port" 13602 "args" (printf "server --listen 0.0.0.0:13602 --target unix:/run/gas/broker/helper.sock --allow-dns %s" $sandbox))
  (dict "name" "tunnel-channel" "uid" 64013 "port" 13603 "args" (printf "server --listen 0.0.0.0:13603 --target unix:/run/gas/channel/http.sock --allow-dns %s" $sandbox)) }}
{{- else }}
{{- $tunnels = list
  (dict "name" "tunnel-control" "uid" 64013 "port" 13601 "args" (printf "server --listen 0.0.0.0:13601 --target unix:/run/gas/sandbox/helper.sock --allow-dns %s" $governance))
  (dict "name" "tunnel-broker" "uid" 64010 "args" (printf "client --listen unix:/run/gas/broker-helper.sock --target %s:13602 --verify-dns %s" $governance $governance))
  (dict "name" "tunnel-channel" "uid" 64013 "args" (printf "client --listen unix:/run/gas/channel-http.sock --target %s:13603 --verify-dns %s" $governance $governance)) }}
{{- end }}
{{- range $tunnels }}
- name: {{ .name }}
  image: {{ $.gas.tunnel.image }}
  # The socket it makes is its group's, 64000, which GAS's accounts share; ghostunnel has no umask setting.
  command: ["/bin/sh", "-c"]
  args:
    - umask 0007 && exec ghostunnel {{ .args }} --cert /etc/tunnel/tls.crt --key /etc/tunnel/tls.key --cacert /etc/tunnel/ca.crt --close-timeout 0s
  {{- with .port }}
  ports:
    - {name: {{ $.side | trunc 3 }}-{{ . }}, containerPort: {{ . }}}
  {{- end }}
  securityContext:
    runAsUser: {{ .uid }}
    runAsGroup: 64000
    {{- include "l8s.containerSecurityContext" $root | nindent 4 }}
  resources:
    requests:
      cpu: 10m
      memory: 16Mi
    limits:
      memory: 64Mi
  volumeMounts:
    - {name: run, mountPath: /run/gas}
    - {name: tunnel, mountPath: /etc/tunnel, readOnly: true}
{{- end }}
{{- end }}

{{- /* GAS's own sandbox helper, booting the session's microVM, which is its child: so the pod is charged for its
memory, and asks for /dev/kvm from the device plugin. Arguments: root, gas, and agent. */}}
{{- define "l8s.gasHelper" -}}
- name: sandbox
  image: {{ .gas.image }}
  command: ["/opt/gas/bin/sandbox-helper", "--config", "/etc/gas/sandbox-helper.json"]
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
    - {name: run, mountPath: /run/gas}
    - {name: sandbox, mountPath: /var/lib/gas-sandbox}
    - {name: config, mountPath: /etc/gas/sandbox-helper.json, subPath: sandbox-helper.json, readOnly: true}
    - {name: tmp, mountPath: /tmp}
{{- end }}
