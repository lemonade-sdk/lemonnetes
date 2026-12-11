#!/bin/sh
# Claude Code's headersHelper for the gateway's /mcp: the person's key, read from its Secret at each connection.
printf '{"Authorization": "Bearer %s"}\n' "$(cat /etc/l8s/key)"
