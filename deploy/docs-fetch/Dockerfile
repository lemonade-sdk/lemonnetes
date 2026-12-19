# The docs fetcher's image: the MCP project's fetch server, mcp-server-fetch, from the wheels requirements.txt pins
# by hash. docker build -t l8s-docs-fetch deploy/docs-fetch
# requirements.txt comes from: echo mcp-server-fetch==VERSION | uv pip compile - --universal --python-version 3.13
#   --generate-hashes --no-header --no-annotate -o requirements.txt
# Wheels only, chosen for the target's platform, so --platform linux/amd64,linux/arm64 builds both on either. Each
# download below is retried, as PyPI and snapshot.debian.org can be slow or refuse a burst, and still checked by hash.
FROM --platform=$BUILDPLATFORM docker.io/library/python:3.15-slim-trixie@sha256:b70a7fb3e60ceaf202ec9643be7d05cfddd334840ec58c54cda64242d743e41d AS build
ARG TARGETARCH
COPY requirements.txt /
RUN case $TARGETARCH in amd64) arch=x86_64 ;; arm64) arch=aarch64 ;; esac; \
    pip install --no-cache-dir --no-compile --disable-pip-version-check --root-user-action=ignore --retries 10 --timeout 60 \
      --require-hashes --only-binary=:all: --target /app \
      --python-version 3.13 --implementation cp --abi cp313 --abi abi3 --abi none \
      --platform "manylinux_2_17_$arch" --platform "manylinux_2_28_$arch" --platform "manylinux_2_34_$arch" \
      -r /requirements.txt
# Debian's security updates the distroless base lacks: libssl3t64 3.5.10-1~deb13u1 fixes CVE-2026-107494 and
# CVE-2026-124709, and libc6 and libc-bin 2.41-12+deb13u6 fix CVE-2026-136270. Their files and their dpkg records,
# which scanners read, replace the base's, from Debian's snapshot archive, pinned by hash.
RUN set -eu; \
    openssl=20261204T051318Z/pool/updates/main/o/openssl; glibc=20261208T173612Z/pool/updates/main/g/glibc; \
    case $TARGETARCH in \
      amd64) set -- 0637cf06d62cb22ef7b285b2e9b43a2ad6c27efcd6cc477e4b17115ded573031 $openssl/libssl3t64_3.5.10-1~deb13u1 \
               e9bb3497fa0def62266ef6300d07ce830ef52d52922352723417d3719ef87f0e $glibc/libc6_2.41-12+deb13u6 \
               dd40c7d860e114b554160c0c2834b91dd2d8f01d0ed20c7c429621aee15dd3b0 $glibc/libc-bin_2.41-12+deb13u6 ;; \
      arm64) set -- 4b4eaf64e5c5eccbbd561f30620f4e37e66b32de0cde5f90c7c44f5c2a42fc56 $openssl/libssl3t64_3.5.10-1~deb13u1 \
               ebcfd639bfc151e63d4826ea573aebc2a1cda2e0558b544fe712ea0fbd58ac30 $glibc/libc6_2.41-12+deb13u6 \
               4974b72a1dbe563e3331c9072a670707773bd4c416cb06d3aad7c1962703e468 $glibc/libc-bin_2.41-12+deb13u6 ;; \
    esac; \
    mkdir -p /debs/var/lib/dpkg/status.d; \
    while [ $# -gt 0 ]; do \
      deb=/${2##*/}_$TARGETARCH.deb; \
      for try in 1 2 3 4 5 6; do \
        python3 -c 'import socket, sys, urllib.request; socket.setdefaulttimeout(60); urllib.request.urlretrieve(sys.argv[1], sys.argv[2])' \
          "https://snapshot.debian.org/archive/debian-security/$2_$TARGETARCH.deb" "$deb" && break; \
        [ "$try" != 6 ] || exit 1; \
        sleep $((try * try * 5)); \
      done; \
      echo "$1  $deb" | sha256sum -c -; \
      package=$(dpkg-deb -f "$deb" Package); \
      dpkg-deb -x "$deb" /debs; \
      dpkg-deb -f "$deb" > "/debs/var/lib/dpkg/status.d/$package"; \
      dpkg-deb --ctrl-tarfile "$deb" | tar -xO ./md5sums > "/debs/var/lib/dpkg/status.d/$package.md5sums"; \
      shift 2; \
    done

FROM gcr.io/distroless/python3-debian13:nonroot@sha256:ea9e345788506e3b546f48ac256f461ab4c98bd08360878ae27fb1ec500304f0
COPY --from=build /app /app
COPY --from=build /debs /
COPY sitecustomize.py /app/
ENV PYTHONPATH=/app PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1
ENTRYPOINT ["python3", "-m", "mcp_server_fetch"]
