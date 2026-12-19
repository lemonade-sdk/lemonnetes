# The gateway's image, which also holds the code runner: docker build -t l8s-gateway crates
# The CLI alone: docker build --target cli --output <directory> crates
# The CLI for Windows: docker build --target cli-windows --output <directory> crates, or cli-windows-arm64 for Arm
# A release's CLI, which installs its release's chart by default: add --build-arg L8S_VERSION=<the chart's version>
# The third-party notices alone: docker build --target notices --output <directory> crates
# The image and the Linux CLI cross-compile, so --platform linux/amd64,linux/arm64 builds both on either.
# Rust's image for the crates' tests, as CONTRIBUTING runs them: docker build --target test -t l8s-crates-test crates
FROM --platform=$BUILDPLATFORM docker.io/library/rust:1.100.1-slim-trixie@sha256:391b75c3f92c9be38199a8c5b93a4e05394f1b33e288aac99f327706f918a578 AS debian
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# Packages come from the Debian snapshot the base image was built from, so a rebuild matches byte for byte.
RUN echo "APT::Snapshot \"$(sed -n 's|^# http://snapshot.debian.org/archive/debian/||p' /etc/apt/sources.list.d/debian.sources)\"; Acquire::Check-Valid-Until \"false\";" \
      > /etc/apt/apt.conf.d/snapshot

# Not FROM rust, whose RUSTUP_TOOLCHAIN would skip rust-toolchain.toml's lint components.
FROM debian AS test
# l8s join reads the host's routes with iproute2's ip, and its tests read this one's.
RUN apt-get -o Acquire::Retries=5 update; \
    apt-get -o Acquire::Retries=5 install -y --no-install-recommends iproute2; \
    rm -rf /var/lib/apt/lists/*

FROM debian AS rust
# The image's own toolchain is the one rust-toolchain.toml pins, without its lint components.
ENV RUSTUP_TOOLCHAIN=$RUST_VERSION

# curl retries a transient error, which ADD's download takes for a digest mismatch.
FROM debian AS download
RUN apt-get -o Acquire::Retries=5 update; \
    apt-get -o Acquire::Retries=5 install -y --no-install-recommends curl; \
    rm -rf /var/lib/apt/lists/*

FROM download AS zig
ARG BUILDARCH
RUN case $BUILDARCH in \
      amd64) set -- x86_64 3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a ;; \
      arm64) set -- aarch64 a1546d5646eb184437918d6635ca6b762a0e889eac09cef720ee7a1ed3fe7795 ;; \
    esac; \
    curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 --speed-limit 1024 --speed-time 20 -o /zig.tar.xz "https://ziglang.org/download/0.17.1/zig-$1-linux-0.17.1.tar.xz"; \
    echo "$2  /zig.tar.xz" | sha256sum -c -

FROM rust AS zigbuild
COPY --from=zig /zig.tar.xz /tmp/
RUN apt-get -o Acquire::Retries=5 update; \
    apt-get -o Acquire::Retries=5 install -y --no-install-recommends xz-utils; \
    rm -rf /var/lib/apt/lists/*; \
    mkdir /opt/zig; \
    tar -xJf /tmp/zig.tar.xz -C /opt/zig --strip-components=1; \
    rm /tmp/zig.tar.xz; \
    cargo install --locked --root /usr/local cargo-zigbuild@0.24.1 cargo-auditable@0.7.8 cargo-chef@0.1.78
ENV PATH=/opt/zig:$PATH
WORKDIR /src

# The crates' manifests and lock, alone, so each build below compiles its dependencies in a layer that a change to
# the sources alone leaves cached.
FROM zigbuild AS recipe
COPY . .
RUN cargo chef prepare --recipe-path /recipe.json

# Linked statically with musl, so the image holds nothing else. cargo-auditable records each binary's crates in
# it, for the image's SBOM and for scanners.
FROM zigbuild AS build
ARG TARGETARCH
COPY --from=recipe /recipe.json /
RUN case $TARGETARCH in amd64) target=x86_64-unknown-linux-musl ;; arm64) target=aarch64-unknown-linux-musl ;; esac; \
    echo "$target" > /target; \
    rustup target add "$target"; \
    cargo chef cook --recipe-path /recipe.json --release --locked --zigbuild --target "$target" -p gateway -p runner
COPY . .
RUN target=$(cat /target); \
    cargo auditable zigbuild --release --locked --target "$target" -p gateway -p runner; \
    cp "target/$target/release/l8s-gateway" "target/$target/release/l8s-code-runner" /; \
    touch -d @0 /l8s-gateway /l8s-code-runner

# Linked statically with musl, so it runs on any distribution.
FROM zigbuild AS build-cli
ARG TARGETARCH
COPY --from=recipe /recipe.json /
RUN case $TARGETARCH in amd64) target=x86_64-unknown-linux-musl ;; arm64) target=aarch64-unknown-linux-musl ;; esac; \
    echo "$target" > /target; \
    rustup target add "$target"; \
    cargo chef cook --recipe-path /recipe.json --release --locked --zigbuild --target "$target" -p cli
COPY . .
ARG L8S_VERSION
RUN target=$(cat /target); \
    cargo auditable zigbuild --release --locked --target "$target" -p cli; \
    cp "target/$target/release/l8s" /

FROM scratch AS cli
COPY --from=build-cli /l8s /l8s

FROM rust AS build-windows
COPY --from=zigbuild /usr/local/bin/cargo-auditable /usr/local/bin/cargo-chef /usr/local/bin/
RUN apt-get -o Acquire::Retries=5 update; \
    apt-get -o Acquire::Retries=5 install -y --no-install-recommends gcc-mingw-w64-x86-64; \
    rm -rf /var/lib/apt/lists/*; \
    rustup target add x86_64-pc-windows-gnu
# Otherwise the executable carries the time it was linked, and symbols named after rustc's random temporary
# directories.
ENV CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-C link-arg=-Wl,--no-insert-timestamp" \
    CARGO_PROFILE_RELEASE_STRIP=symbols
WORKDIR /src
COPY --from=recipe /recipe.json /
RUN cargo chef cook --recipe-path /recipe.json --release --locked --target x86_64-pc-windows-gnu -p cli
COPY . .
ARG L8S_VERSION
RUN cargo auditable build --release --locked -p cli --target x86_64-pc-windows-gnu

FROM scratch AS cli-windows
COPY --from=build-windows /src/target/x86_64-pc-windows-gnu/release/l8s.exe /l8s.exe

# Rust's gnullvm targets expect LLVM's MinGW toolchain, whose libunwind zig also provides. -Brepro is
# LLD's --no-insert-timestamp.
FROM zigbuild AS build-windows-arm64
ENV CARGO_TARGET_AARCH64_PC_WINDOWS_GNULLVM_RUSTFLAGS="-C link-arg=-lunwind -C link-arg=-Wl,-Brepro"
COPY --from=recipe /recipe.json /
RUN rustup target add aarch64-pc-windows-gnullvm; \
    cargo chef cook --recipe-path /recipe.json --release --locked --zigbuild --target aarch64-pc-windows-gnullvm -p cli
COPY . .
ARG L8S_VERSION
RUN cargo auditable zigbuild --release --locked --target aarch64-pc-windows-gnullvm -p cli

FROM scratch AS cli-windows-arm64
COPY --from=build-windows-arm64 /src/target/aarch64-pc-windows-gnullvm/release/l8s.exe /l8s.exe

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
WORKDIR /src
COPY . .
RUN mkdir /about /licenses; \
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
