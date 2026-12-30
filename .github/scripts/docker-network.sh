#!/usr/bin/env bash
# Create the Docker network NAME, unless it exists, on the first /24 of 198.19.128.0/17 that neither a
# route of this host's nor another Docker network holds, and print its subnet. RFC 2544 reserves
# 198.18.0.0/15 for benchmarking, so no VPN or Wi-Fi hands a client an address whose replies would take
# the network's route.
set -euo pipefail

name=${1:?usage: docker-network.sh NAME}
if subnet=$(grep -m1 '^198\.19\.' < <(docker network inspect -f '{{range .IPAM.Config}}{{println .Subnet}}{{end}}' "$name" 2>/dev/null)); then
  IFS=. read -r _ _ third _ <<< "$subnet"
  if [ "$third" -ge 128 ]; then
    echo "$subnet"
    exit 0
  fi
fi
if docker network inspect "$name" >/dev/null 2>&1; then
  echo "docker-network.sh: the network $name exists outside 198.19.128.0/17" >&2
  exit 1
fi
for third in $(seq 128 255); do
  subnet=198.19.$third.0/24
  # Any route inside or around it but the default, such as a VPN's or a bridge's, takes the next.
  routes=$(ip -4 route show table all root "$subnet"; ip -4 route show table all match "$subnet" | grep -v '^default ' || true)
  if [ -n "$routes" ]; then
    continue
  fi
  # Docker refuses a subnet another of its networks holds, as one created since the check above would.
  # An explicit gateway, since some Docker versions record none, and k3d refuses a network without one.
  if error=$(docker network create --subnet "$subnet" --gateway "198.19.$third.1" "$name" 2>&1 >/dev/null); then
    echo "$subnet"
    exit 0
  fi
  case $error in
    *overlaps*) ;;
    *) echo "$error" >&2; exit 1 ;;
  esac
done
echo "docker-network.sh: no free /24 in 198.19.128.0/17 for $name" >&2
exit 1
