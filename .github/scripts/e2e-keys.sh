#!/usr/bin/env bash
# Sourced, with l8s on PATH: adds the end-to-end tests' people, and issues and exports their keys as a member of
# l8s:operators, which the admission policy requires; $expired names the Session of KEY_EXPIRED, which has expired.
l8s user add alice --clearance finance,legal
l8s user add bob --clearance legal
# Four people at one label, who share its engine's slots. On a runner's CPU, eight can wait past the gateway's 30 s for a slot.
for n in $(seq 4); do l8s user add "person-$n" --clearance finance; done
export L8S_AS=ci-operator L8S_AS_GROUPS=l8s:operators
KEY_PUBLIC=$(l8s key create --user alice --expires 1h --print)
KEY_FINANCE=$(l8s key create --user alice --label finance --expires 1h --print)
KEY_FINANCE_LEGAL=$(l8s key create --user alice --label finance,legal --expires 1h --print)
KEY_LEGAL=$(l8s key create --user bob --label legal --expires 1h --print)
KEY_CLOSED=$(l8s key create --user bob --label legal --expires 1h --print)
printf '%s' "$KEY_CLOSED" | l8s key close
KEYS_PEOPLE=$(for n in $(seq 4); do l8s key create --user "person-$n" --label finance --expires 1h --print; done)
# A key past its expiry, made as an operator could, without the CLI's margin.
KEY_EXPIRED=l8s-$(openssl rand -hex 32)
expired=$(printf '%s' "$KEY_EXPIRED" | sha256sum | cut -d' ' -f1)
uid=$(kubectl -n lemonade get user bob -o jsonpath='{.metadata.uid}')
kubectl -n lemonade create --as ci-operator --as-group l8s:operators -f - <<YAML
{apiVersion: l8s.lemonade-server.ai/v1alpha1, kind: Session, spec: {label: [legal], expirationTime: "2026-01-01T00:00:00Z"},
 metadata: {name: $expired, ownerReferences: [{apiVersion: l8s.lemonade-server.ai/v1alpha1, kind: User, name: bob, uid: $uid}]}}
YAML
export KEY_PUBLIC KEY_FINANCE KEY_FINANCE_LEGAL KEY_LEGAL KEY_CLOSED KEY_EXPIRED KEYS_PEOPLE
