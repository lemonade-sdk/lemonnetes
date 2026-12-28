# Lemonade's server, from the release values.yaml pins, without the compiler and the rest of Ubuntu its image holds:
# docker build -t l8s-lemonade deploy/lemonade
# For amd64 and arm64: Lemonade's lemond, its CLI, and its resources, on Debian with what Lemonade runs (sh, tar, unzip,
# xz, and lscpu), what the chart's scripts run (curl, Perl's JSON::PP, awk, and coreutils), GCC's libatomic, which
# whisper.cpp's ROCm build loads, and the Vulkan loader and Mesa's AMD driver, which llama.cpp's Vulkan builds load.
# Engines arrive as the builds the download Job installs, so none is here.
# One moment of Debian's snapshot archive, for both stages below.
ARG SNAPSHOT=20261216T000000Z

# Lemonade's image is amd64 only; its resources are the same files on every architecture.
FROM --platform=linux/amd64 ghcr.io/lemonade-sdk/lemonade-server:v2026.52.0@sha256:9d9bb0813fed04a0c65944ad31e53284deb61063d73c4cf39961dc3994a2e60d AS lemonade

# lemond and its CLI for each architecture, from the same release's embeddable archives, which Lemonade's release
# builds from the tag, as it builds its image.
FROM --platform=$BUILDPLATFORM docker.io/library/debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS lemond
ADD --checksum=sha256:8072987e5696494bd812352b0feda26c42929a16bae5497803072e9b7564af8c \
    https://github.com/lemonade-sdk/lemonade/releases/download/v2026.52.0/lemonade-embeddable-2026.52.0-ubuntu-x64.tar.gz /src/amd64.tar.gz
ADD --checksum=sha256:6128a3f640904943ba797eb00e170a9e06a2aba95c621c4b70c5469174c62a7c \
    https://github.com/lemonade-sdk/lemonade/releases/download/v2026.52.0/lemonade-embeddable-2026.52.0-ubuntu-arm64.tar.gz /src/arm64.tar.gz
ARG TARGETARCH
RUN mkdir /out && \
    tar -xzf "/src/$TARGETARCH.tar.gz" -C /out --strip-components=1 --wildcards '*/lemond' '*/lemonade' && \
    touch -d @0 /out/lemond /out/lemonade

# RADV, Mesa's Vulkan driver for AMD GPUs, at the Mesa version Lemonade's image has, from Debian's source of it, with
# Debian's patches and hardening flags, but without LLVM, which Debian's build links for a fallback to RADV's own
# compiler, ACO, and without window-system support, which llama.cpp's compute doesn't use. Debian 13's own Mesa is
# older, so the image takes only this driver and its manifest, not Debian's mesa-vulkan-drivers.
FROM docker.io/library/debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS radv
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
ARG SNAPSHOT
RUN sed -i -e "s|^URIs: http://deb.debian.org/debian\$|URIs: http://snapshot.debian.org/archive/debian/$SNAPSHOT|" \
      -e "s|^URIs: http://deb.debian.org/debian-security\$|URIs: http://snapshot.debian.org/archive/debian-security/$SNAPSHOT|" \
      /etc/apt/sources.list.d/debian.sources; \
    echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot; \
    apt-get update; \
    apt-get install -y --no-install-recommends build-essential dpkg-dev meson ninja-build pkg-config python3-mako \
      python3-yaml python3-packaging glslang-tools bison flex libdrm-dev libelf-dev libexpat1-dev zlib1g-dev libzstd-dev
ADD --checksum=sha256:91fee469af69e03bf7130605d798e015302cb8cde9aa12d7dc20e82b8e412e20 \
    https://snapshot.debian.org/archive/debian/20251204T203157Z/pool/main/m/mesa/mesa_25.2.8-2.dsc /src/
ADD --checksum=sha256:097842f3e49d996868b38688db87b006f7d4541e93ce86d2f341d8b3e7be7c93 \
    https://snapshot.debian.org/archive/debian/20251204T203157Z/pool/main/m/mesa/mesa_25.2.8.orig.tar.xz /src/
ADD --checksum=sha256:99b6f5c0fa7da266335e42290b14ced2084cc5b3302011eb5cf465baa4b58869 \
    https://snapshot.debian.org/archive/debian/20251204T203157Z/pool/main/m/mesa/mesa_25.2.8-2.debian.tar.xz /src/
RUN cd /src; \
    dpkg-source --no-check -x mesa_25.2.8-2.dsc mesa; \
    cd mesa; \
    eval "$(dpkg-buildflags --export=sh)"; \
    lib=usr/lib/$(dpkg-architecture -qDEB_HOST_MULTIARCH); \
    icd=radeon_icd.$(uname -m).json; \
    meson setup build --buildtype=plain --prefix=/usr --libdir="${lib#usr/}" -Db_ndebug=true \
      -Dvulkan-drivers=amd -Dgallium-drivers= -Dplatforms= -Dllvm=disabled -Dopengl=false -Dgles1=disabled \
      -Dgles2=disabled -Degl=disabled -Dgbm=disabled -Dglx=disabled -Dvideo-codecs= -Dvulkan-layers= -Dtools= \
      -Dbuild-tests=false -Dzstd=enabled -Dexpat=enabled; \
    ninja -C build src/amd/vulkan/libvulkan_radeon.so "src/amd/vulkan/$icd"; \
    install -D -m 644 build/src/amd/vulkan/libvulkan_radeon.so "/out/$lib/libvulkan_radeon.so"; \
    install -D -m 644 "build/src/amd/vulkan/$icd" "/out/usr/share/vulkan/icd.d/$icd"; \
    # Mesa's licenses, as Debian's packages of it carry them.
    install -D -m 644 debian/copyright /out/usr/share/doc/mesa/copyright; \
    # Stripped, as Debian ships it, and at a fixed time, so a build from the cache matches one without it.
    strip --strip-unneeded "/out/$lib/libvulkan_radeon.so"; \
    find /out -exec touch -h -d @0 {} +

FROM docker.io/library/debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# Packages come from one moment of Debian's snapshot archive, its security updates included, so a rebuild installs the
# same versions. That's HTTP, since the image has no CA certificates yet, and apt checks the snapshot's signature. Then
# apt goes, so the image has no package manager, only dpkg's records, which scanners and SBOMs read, and so do the
# packages of Debian's base image that no program here loads or runs: bash, PAM, systemd's libraries, shadow's login
# and passwd, and the like, whose dependents (util-linux, for lscpu, and perl-base) run without them here. Perl's
# modules come without the rest of Perl, since the chart's scripts need only JSON::PP. RADV's own libraries come by
# name, since no package of the image holds it.
ARG SNAPSHOT
RUN sed -i -e "s|^URIs: http://deb.debian.org/debian\$|URIs: http://snapshot.debian.org/archive/debian/$SNAPSHOT|" \
      -e "s|^URIs: http://deb.debian.org/debian-security\$|URIs: http://snapshot.debian.org/archive/debian-security/$SNAPSHOT|" \
      /etc/apt/sources.list.d/debian.sources; \
    echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot; \
    apt-get update; \
    apt-get upgrade -y; \
    apt-get install -y --no-install-recommends ca-certificates curl libatomic1 libdrm-amdgpu1 libelf1t64 libexpat1 \
      libgomp1 libvulkan1 perl-modules-5.40 unzip xz-utils; \
    rm -rf /var/lib/apt/lists/*; \
    # As Lemonade's image runs it: uid 10001, its home its install, which the chart replaces with volumes.
    echo 'lemonade:x:10001:10001::/opt/lemonade:/usr/sbin/nologin' >> /etc/passwd; \
    echo 'lemonade:x:10001:' >> /etc/group; \
    install -d -o 10001 -g 10001 -m 700 /run/lemonade; \
    install -d -o 10001 -g 10001 /opt/lemonade /opt/lemonade/.config /opt/lemonade/.config/lemonade /opt/lemonade/.cache \
      /opt/lemonade/.cache/huggingface /opt/lemonade/.cache/lemonade; \
    dpkg --purge apt libapt-pkg7.0 sqv debian-archive-keyring libseccomp2; \
    dpkg --purge --force-remove-essential --force-remove-protected --force-depends bash bsdutils diffutils hostname \
      init-system-helpers sysvinit-utils ncurses-bin ncurses-base login login.defs passwd mount libpam-modules \
      libpam-modules-bin libpam-runtime libpam0g libaudit1 libaudit-common libcap-ng0 libsemanage2 libsemanage-common \
      libsepol2 libdb5.3t64 libsqlite3-0 liblastlog2-2 libsystemd0 libudev1 liblz4-1 libxxhash0 libmount1 libblkid1 \
      libdebconfclient0 tzdata openssl openssl-provider-legacy; \
    rm -rf /etc/apt /var/cache/apt /var/lib/apt /var/cache/ldconfig/aux-cache /var/cache/debconf/*-old /var/log/apt \
      /var/log/alternatives.log /var/log/dpkg.log
COPY --from=radv /out/ /
COPY --from=lemond /out/lemond /out/lemonade /opt/lemonade/
COPY --from=lemonade /opt/lemonade/resources /opt/lemonade/resources
# Each engine build the chart selects, pinned by SHA-256, so Lemonade refuses any other bytes under its name.
SHELL ["/bin/sh", "-eu", "-c"]
RUN --mount=type=bind,source=engine-pins.json,target=/tmp/engine-pins.json \
    --mount=type=bind,source=pin-engines.pl,target=/tmp/pin-engines.pl \
    perl /tmp/pin-engines.pl /tmp/engine-pins.json /opt/lemonade/resources/backend_versions.json; \
    touch -d @0 /opt/lemonade/resources/backend_versions.json
# Lemonade's license, which its image doesn't carry, from its repository at the release's tag.
ADD --checksum=sha256:538c7744904f665cd2d9f28c1068e3298538244984d73ce265af22b4cac6cf31 \
    https://raw.githubusercontent.com/lemonade-sdk/lemonade/v2026.52.0/LICENSE /usr/share/doc/lemonade/LICENSE
ENV HOME=/opt/lemonade XDG_RUNTIME_DIR=/run/lemonade PATH=/opt/lemonade:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
WORKDIR /opt/lemonade
USER 10001:10001
EXPOSE 13305
CMD ["./lemond", "--host", "0.0.0.0"]
