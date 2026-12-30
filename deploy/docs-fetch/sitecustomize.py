"""Keeps httpx's and httpcore's request lines, which name each page fetched, out of the docs
fetcher's log; their warnings and errors still go there. mcp-server-fetch builds its MCPServer at
the SDK's INFO level, with no setting to change it, and the SDK's logging.basicConfig leaves these
loggers' own levels alone. Python imports this module from PYTHONPATH as it starts."""

import logging

for name in ("httpx", "httpcore"):
    logging.getLogger(name).setLevel(logging.WARNING)
