# The docs fetcher's image: the MCP project's fetch server, mcp-server-fetch, from the wheels requirements.txt pins
# by hash. docker build -t l8s-docs-fetch deploy/docs-fetch
# requirements.txt comes from: echo mcp-server-fetch==VERSION | uv pip compile - --universal --python-version 3.13
#   --generate-hashes --no-header --no-annotate -o requirements.txt
# Wheels only, chosen for the target's platform, so --platform linux/amd64,linux/arm64 builds both on either. The
# download is retried, as PyPI can be slow or refuse a burst, and still checked by hash.
FROM --platform=$BUILDPLATFORM docker.io/library/python:3.15-slim-trixie@sha256:b70a7fb3e60ceaf202ec9643be7d05cfddd334840ec58c54cda64242d743e41d AS build
ARG TARGETARCH
COPY requirements.txt /
RUN case $TARGETARCH in amd64) arch=x86_64 ;; arm64) arch=aarch64 ;; esac; \
    pip install --no-cache-dir --no-compile --disable-pip-version-check --root-user-action=ignore --retries 10 --timeout 60 \
      --require-hashes --only-binary=:all: --target /app \
      --python-version 3.13 --implementation cp --abi cp313 --abi abi3 --abi none \
      --platform "manylinux_2_17_$arch" --platform "manylinux_2_28_$arch" --platform "manylinux_2_34_$arch" \
      -r /requirements.txt

FROM gcr.io/distroless/python3-debian13:nonroot@sha256:ea9e345788506e3b546f48ac256f461ab4c98bd08360878ae27fb1ec500304f0
COPY --from=build /app /app
COPY sitecustomize.py /app/
ENV PYTHONPATH=/app PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1
ENTRYPOINT ["python3", "-m", "mcp_server_fetch"]
