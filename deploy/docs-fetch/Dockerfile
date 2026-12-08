# The docs fetcher's image: the MCP project's fetch server, mcp-server-fetch, from the wheels requirements.txt pins
# by hash. docker build -t l8s-docs-fetch deploy/docs-fetch
# requirements.txt comes from: echo mcp-server-fetch==VERSION | uv pip compile - --universal --python-version 3.13
#   --generate-hashes --no-header --no-annotate -o requirements.txt
# Wheels only, chosen for the target's platform, so --platform linux/amd64,linux/arm64 builds both on either.
FROM --platform=$BUILDPLATFORM docker.io/library/python:3.15-slim-trixie@sha256:08a4c22c92b79ec821a7ad49768480039ee5b7accac3955228e75366e30abc8e AS build
ARG TARGETARCH
COPY requirements.txt /
RUN case $TARGETARCH in amd64) arch=x86_64 ;; arm64) arch=aarch64 ;; esac; \
    pip install --no-cache-dir --no-compile --disable-pip-version-check --root-user-action=ignore \
      --require-hashes --only-binary=:all: --target /app \
      --python-version 3.13 --implementation cp --abi cp313 --abi abi3 --abi none \
      --platform "manylinux_2_17_$arch" --platform "manylinux_2_28_$arch" --platform "manylinux_2_34_$arch" \
      -r /requirements.txt
# Debian's libssl3t64 3.5.10-1~deb13u1 fixes CVE-2026-107494 and CVE-2026-124709, which the distroless base's 3.5.9 has.
# Its files and its dpkg record, which scanners read, replace the base's, from Debian's snapshot archive, pinned by hash.
RUN set -eu; \
    case $TARGETARCH in \
      amd64) sha256=0637cf06d62cb22ef7b285b2e9b43a2ad6c27efcd6cc477e4b17115ded573031 ;; \
      arm64) sha256=4b4eaf64e5c5eccbbd561f30620f4e37e66b32de0cde5f90c7c44f5c2a42fc56 ;; \
    esac; \
    deb=libssl3t64_3.5.10-1~deb13u1_$TARGETARCH.deb; \
    python3 -c 'import sys, urllib.request; urllib.request.urlretrieve(sys.argv[1], sys.argv[2])' \
      "https://snapshot.debian.org/archive/debian-security/20261204T051318Z/pool/updates/main/o/openssl/$deb" "/$deb"; \
    echo "$sha256  /$deb" | sha256sum -c -; \
    dpkg-deb -x "/$deb" /libssl; \
    mkdir -p /libssl/var/lib/dpkg/status.d; \
    dpkg-deb -f "/$deb" > /libssl/var/lib/dpkg/status.d/libssl3t64; \
    dpkg-deb --ctrl-tarfile "/$deb" | tar -xO ./md5sums > /libssl/var/lib/dpkg/status.d/libssl3t64.md5sums

FROM gcr.io/distroless/python3-debian13:nonroot@sha256:a776eb5b6be753e3b29c1c45ddb7c4f1c1f813c35089f9598686d2b3b2e984ec
COPY --from=build /app /app
COPY --from=build /libssl /
ENV PYTHONPATH=/app PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1
ENTRYPOINT ["python3", "-m", "mcp_server_fetch"]
