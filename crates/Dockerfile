# The gateway's image, which also holds the code runner: docker build -t l8s-gateway crates
# The CLI alone: docker build --target cli --output <directory> crates, with --platform windows/amd64 or windows/arm64
# for Windows
# A release's CLI, which installs its release's chart by default: add --build-arg L8S_VERSION=<the chart's version>
# The third-party notices alone: docker build --target notices --output <directory> crates
# The image and the CLI cross-compile, so --platform linux/amd64,linux/arm64 builds both on either.
# Rust's image for the crates' tests, as CONTRIBUTING runs them: docker build --target test -t l8s-crates-test crates
FROM --platform=$BUILDPLATFORM docker.io/library/rust:1.100.1-slim-trixie@sha256:391b75c3f92c9be38199a8c5b93a4e05394f1b33e288aac99f327706f918a578 AS debian
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# Packages come from the Debian snapshot the base image was built from, so a rebuild matches byte for byte.
RUN echo "APT::Snapshot \"$(sed -n 's|^# http://snapshot.debian.org/archive/debian/||p' /etc/apt/sources.list.d/debian.sources)\"; Acquire::Check-Valid-Until \"false\";" \
      > /etc/apt/apt.conf.d/snapshot

# Not FROM rust, whose RUSTUP_TOOLCHAIN would skip rust-toolchain.toml's lint components.
FROM debian AS test
# l8s join reads the host's routes with iproute2's ip, and its tests read this one's; l8s install's
# download tests run curl, as its plan does.
RUN apt-get -o Acquire::Retries=5 update; \
    apt-get -o Acquire::Retries=5 install -y --no-install-recommends curl iproute2; \
    rm -rf /var/lib/apt/lists/*

FROM debian AS rust
# The image's own toolchain is the one rust-toolchain.toml pins, without its lint components.
ENV RUSTUP_TOOLCHAIN=$RUST_VERSION

# curl retries a transient error, which ADD's download takes for a digest mismatch.
FROM debian AS download
RUN apt-get -o Acquire::Retries=5 update; \
    apt-get -o Acquire::Retries=5 install -y --no-install-recommends curl; \
    rm -rf /var/lib/apt/lists/*

# From Zig's community mirrors, in random order, as Zig asks of CI, then ziglang.org; the checksum holds each to the
# same bytes.
FROM download AS zig
ARG BUILDARCH
RUN case $BUILDARCH in \
      amd64) set -- x86_64 3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a ;; \
      arm64) set -- aarch64 a1546d5646eb184437918d6635ca6b762a0e889eac09cef720ee7a1ed3fe7795 ;; \
    esac; \
    mirrors=$(curl -fsSL --retry 3 --connect-timeout 10 --max-time 30 https://ziglang.org/download/community-mirrors.txt | shuf || true); \
    for url in $mirrors https://ziglang.org/download/0.17.1; do \
      if curl -fsSL --retry 2 --retry-all-errors --connect-timeout 10 --speed-limit 1024 --speed-time 20 -o /zig.tar.xz "$url/zig-$1-linux-0.17.1.tar.xz" && \
         echo "$2  /zig.tar.xz" | sha256sum -c -; then \
        exit 0; \
      fi; \
    done; \
    exit 1

# cargo-zigbuild, cargo-auditable, and cargo-chef, as each release built them for the build machine.
FROM download AS tools
ARG BUILDARCH
RUN case $BUILDARCH in \
      amd64) arch=x86_64; set -- 32581c8e13f27a807bb244aaaac870522f5b51263c766cf77b1a99771ce9fa5c \
        b45933cd4e6ad7be0b70bf62de81efd7ff33c6d254bfba059137aa0a6a9b6783 70ef940ef90d04d122f0176fdb8d6c39069191b484a1eaa29b327370c2e1c3c0 ;; \
      arm64) arch=aarch64; set -- 70bb4c9cc71a6d16211b9079996e3cd588671053312adeff4d043499ed887601 \
        a5c316bafde3585b85c55c568dbb9153f144f7dbbaa6c663c2a9037e3df66fe9 a47e13fba89c2895f5a5c3d0844acd2a5fd416eceb3a6f9dfb26e28155099f4e ;; \
    esac; \
    mkdir /tools; \
    for release in rust-cross/cargo-zigbuild/v0.24.1 rust-secure-code/cargo-auditable/v0.7.8 LukeMathWalker/cargo-chef/v0.1.78; do \
      name=${release#*/}; \
      name=${name%/*}; \
      curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 --speed-limit 1024 --speed-time 20 -o "/tools/$name.tar.xz" \
        "https://github.com/${release%/*}/releases/download/${release##*/}/$name-$arch-unknown-linux-gnu.tar.xz"; \
      echo "$1  /tools/$name.tar.xz" | sha256sum -c -; \
      shift; \
    done

FROM rust AS zigbuild
COPY --from=zig /zig.tar.xz /tmp/
COPY --from=tools /tools /tmp/tools
RUN apt-get -o Acquire::Retries=5 update; \
    apt-get -o Acquire::Retries=5 install -y --no-install-recommends xz-utils; \
    rm -rf /var/lib/apt/lists/*; \
    mkdir /opt/zig; \
    tar -xJf /tmp/zig.tar.xz -C /opt/zig --strip-components=1; \
    for tool in cargo-zigbuild cargo-auditable cargo-chef; do \
      tar -xJf "/tmp/tools/$tool.tar.xz" -C /usr/local/bin --strip-components=1 --wildcards "*/$tool"; \
    done; \
    rm -r /tmp/zig.tar.xz /tmp/tools
ENV PATH=/opt/zig:$PATH

# The stages below work in /src without WORKDIR, whose cache key holds SOURCE_DATE_EPOCH, so a release's build reads
# the layers a build without it cached.
# The crates' manifests and lock, alone, so each build below compiles its dependencies in a layer that a change to
# the sources alone leaves cached.
FROM zigbuild AS recipe
COPY . /src/
RUN cd /src; \
    cargo chef prepare --recipe-path /recipe.json

# Linked statically with musl, so the image holds nothing else. cargo-auditable records each binary's crates in
# it, for the image's SBOM and for scanners.
FROM zigbuild AS build
ARG TARGETARCH
COPY --from=recipe /recipe.json /
RUN case $TARGETARCH in amd64) target=x86_64-unknown-linux-musl ;; arm64) target=aarch64-unknown-linux-musl ;; esac; \
    echo "$target" > /target; \
    rustup target add "$target"; \
    mkdir /src; \
    cd /src; \
    cargo chef cook --recipe-path /recipe.json --release --locked --zigbuild --target "$target" -p gateway -p runner
COPY . /src/
RUN cd /src; \
    target=$(cat /target); \
    cargo auditable zigbuild --release --locked --target "$target" -p gateway -p runner; \
    cp "target/$target/release/l8s-gateway" "target/$target/release/l8s-code-runner" /; \
    touch -d @0 /l8s-gateway /l8s-code-runner

# On Linux, linked statically with musl, so it runs on any distribution. Rust's gnullvm targets expect LLVM's MinGW
# toolchain, whose libunwind zig also provides. -Brepro is LLD's --no-insert-timestamp.
FROM zigbuild AS build-cli
ARG TARGETOS TARGETARCH
ENV CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-C link-arg=-Wl,-Brepro" \
    CARGO_TARGET_AARCH64_PC_WINDOWS_GNULLVM_RUSTFLAGS="-C link-arg=-lunwind -C link-arg=-Wl,-Brepro"
COPY --from=recipe /recipe.json /
RUN case $TARGETOS/$TARGETARCH in \
      linux/amd64) target=x86_64-unknown-linux-musl ;; \
      linux/arm64) target=aarch64-unknown-linux-musl ;; \
      windows/amd64) target=x86_64-pc-windows-gnu ;; \
      windows/arm64) target=aarch64-pc-windows-gnullvm ;; \
    esac; \
    echo "$target" > /target; \
    rustup target add "$target"; \
    mkdir /src; \
    cd /src; \
    cargo chef cook --recipe-path /recipe.json --release --locked --zigbuild --target "$target" -p cli
COPY . /src/
ARG L8S_VERSION
RUN cd /src; \
    target=$(cat /target); \
    cargo auditable zigbuild --release --locked --target "$target" -p cli; \
    cp "target/$target/release/l8s$([ "$TARGETOS" != windows ] || echo .exe)" /

FROM scratch AS cli
COPY --from=build-cli /l8s* /

FROM download AS about
ARG BUILDARCH
RUN case $BUILDARCH in \
      amd64) set -- x86_64 3ad1e94ea1e63d69d1961f4fb15ccbbe9575d906111f96d2cb4dce6df48f71b4 ;; \
      arm64) set -- aarch64 eb4d9ff6ebd2518152a8308729431a04b3836e71d2bd5ead7aea69f91a71162e ;; \
    esac; \
    curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 --speed-limit 1024 --speed-time 20 -o /about.tar.gz \
      "https://github.com/EmbarkStudios/cargo-about/releases/download/0.9.3/cargo-about-0.9.3-$1-unknown-linux-musl.tar.gz"; \
    echo "$2  /about.tar.gz" | sha256sum -c -

# The licenses of the crates in the gateway, the code runner, and the CLIs and of the runtimes linked into them,
# then Rust's own notices for its standard library. about.hbs takes Rust's notices, and the texts of the runtimes zig
# bundles, as partials.
FROM rust AS build-notices
COPY --from=about /about.tar.gz /tmp/
RUN tar -xzf /tmp/about.tar.gz -C /usr/local/bin --strip-components=1 --wildcards '*/cargo-about'; \
    rm /tmp/about.tar.gz
COPY --from=zigbuild /opt/zig/LICENSE /zig/zig
COPY --from=zigbuild /opt/zig/lib/libc/musl/COPYRIGHT /zig/musl
COPY --from=zigbuild /opt/zig/lib/libunwind/LICENSE.TXT /zig/libunwind
COPY . /src/
RUN cd /src; \
    mkdir /about /licenses; \
    cp about.hbs /about/; \
    for text in /zig/*; do printf '%s' "$(< "$text")" > "/about/${text##*/}.hbs"; done; \
    sed '1,/<body>/d; /<\/body>/,$d' "$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html" > /about/rust-library.hbs; \
    cargo about generate --fail --locked --name about -o /licenses/NOTICES.html /about; \
    touch -d @0 /licenses /licenses/NOTICES.html

FROM scratch AS notices
COPY --from=build-notices /licenses/NOTICES.html /NOTICES.html

# Its files carry a fixed time, which rewrite-timestamp keeps: BuildKit reuses a layer by its files' contents, so
# a layer cached from another commit's build must match one built at this commit's SOURCE_DATE_EPOCH.
FROM scratch
COPY --from=build /l8s-gateway /l8s-gateway
COPY --from=build /l8s-code-runner /l8s-code-runner
COPY --from=build-notices /licenses /licenses
USER 10002:10002
ENTRYPOINT ["/l8s-gateway"]
