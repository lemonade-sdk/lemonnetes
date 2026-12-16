# Lemonade's server, from the release values.yaml pins, without the compiler and the rest of Ubuntu its image holds:
# docker build -t l8s-lemonade deploy/lemonade
# Lemonade's lemond, its CLI, and its resources, on Debian with what Lemonade runs (sh, tar, unzip, xz, and lscpu), what
# the chart's scripts run (curl, Perl's JSON::PP, and coreutils), GCC's libatomic, which whisper.cpp's ROCm build
# loads, and the Vulkan loader and Mesa's drivers, which llama.cpp's Vulkan builds load. Engines arrive as the builds
# the download Job installs, so none is here.
# One moment of Debian's snapshot archive, for both stages below.
ARG SNAPSHOT=20261216T000000Z

FROM --platform=linux/amd64 ghcr.io/lemonade-sdk/lemonade-server:v2026.50.10@sha256:6a959323c77724c39a362edf6bc08ecf88878e5fc4f54e185c75c222555a855c AS lemonade

# RADV, Mesa's Vulkan driver for AMD GPUs, built from the same Debian Mesa source as the image's mesa-vulkan-drivers,
# with Debian's patches and hardening flags, but without LLVM, which Debian's build links for a fallback to RADV's own
# compiler, ACO, and without window-system support, which llama.cpp's compute doesn't use. It replaces Debian's RADV.
FROM --platform=linux/amd64 docker.io/library/debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS radv
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
ARG SNAPSHOT
RUN sed -i -e "s|^URIs: http://deb.debian.org/debian\$|URIs: http://snapshot.debian.org/archive/debian/$SNAPSHOT|" \
      -e "s|^URIs: http://deb.debian.org/debian-security\$|URIs: http://snapshot.debian.org/archive/debian-security/$SNAPSHOT|" \
      /etc/apt/sources.list.d/debian.sources; \
    echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot; \
    apt-get update; \
    apt-get install -y --no-install-recommends build-essential dpkg-dev meson ninja-build pkg-config python3-mako \
      python3-yaml python3-packaging glslang-tools bison flex libdrm-dev libelf-dev libexpat1-dev zlib1g-dev libzstd-dev
ADD --checksum=sha256:c3605bc68cd140db19523c1b80ecd4aa1d77d5b528f15902995ef9ddbbc8f07e \
    https://snapshot.debian.org/archive/debian/20260627T205430Z/pool/main/m/mesa/mesa_25.0.7-2+deb13u1.dsc /src/
ADD --checksum=sha256:592272df3cf01e85e7db300c449df5061092574d099da275d19e97ef0510f8a6 \
    https://snapshot.debian.org/archive/debian/20250612T145057Z/pool/main/m/mesa/mesa_25.0.7.orig.tar.xz /src/
ADD --checksum=sha256:7ea51db6f4c6a39d28269975b7f652e37333a283819557c5901cbd3eccee446a \
    https://snapshot.debian.org/archive/debian/20260627T205430Z/pool/main/m/mesa/mesa_25.0.7-2+deb13u1.debian.tar.xz /src/
RUN cd /src; \
    dpkg-source --no-check -x mesa_25.0.7-2+deb13u1.dsc mesa; \
    cd mesa; \
    eval "$(dpkg-buildflags --export=sh)"; \
    meson setup build --buildtype=plain --prefix=/usr --libdir=lib/x86_64-linux-gnu -Db_ndebug=true \
      -Dvulkan-drivers=amd -Dgallium-drivers= -Dplatforms= -Dllvm=disabled -Dopengl=false -Dgles1=disabled \
      -Dgles2=disabled -Degl=disabled -Dgbm=disabled -Dglx=disabled -Dvideo-codecs= -Dvulkan-layers= -Dtools= \
      -Dbuild-tests=false -Dzstd=enabled -Dexpat=enabled; \
    ninja -C build src/amd/vulkan/libvulkan_radeon.so; \
    install -D -m 644 build/src/amd/vulkan/libvulkan_radeon.so /out/libvulkan_radeon.so; \
    # Stripped, as Debian ships it, and at a fixed time, so a build from the cache matches one without it.
    strip --strip-unneeded /out/libvulkan_radeon.so; \
    touch -d @0 /out/libvulkan_radeon.so

# amd64 only, as Lemonade's image is, so an Arm host builds it under emulation rather than failing.
FROM --platform=linux/amd64 docker.io/library/debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# Packages come from one moment of Debian's snapshot archive, its security updates included, so a rebuild installs the
# same versions. That's HTTP, since the image has no CA certificates yet, and apt checks the snapshot's signature. Then
# apt goes, so the image has no package manager, only dpkg's records, which scanners and SBOMs read, and so do the
# packages of Debian's base image that no program here loads or runs: bash, PAM, systemd's libraries, shadow's login
# and passwd, and the like, whose dependents (util-linux, for lscpu, and perl-base) run without them here. Perl's
# modules come without the rest of Perl, since the chart's scripts need only JSON::PP. LLVM goes too, with lavapipe,
# Mesa's Vulkan on the CPU, which only it and Debian's RADV load; mesa-vulkan-drivers' record stays, for its source.
ARG SNAPSHOT
RUN sed -i -e "s|^URIs: http://deb.debian.org/debian\$|URIs: http://snapshot.debian.org/archive/debian/$SNAPSHOT|" \
      -e "s|^URIs: http://deb.debian.org/debian-security\$|URIs: http://snapshot.debian.org/archive/debian-security/$SNAPSHOT|" \
      /etc/apt/sources.list.d/debian.sources; \
    echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot; \
    apt-get update; \
    apt-get upgrade -y; \
    apt-get install -y --no-install-recommends ca-certificates curl libatomic1 libdrm-amdgpu1 libgomp1 libvulkan1 \
      mesa-vulkan-drivers perl-modules-5.40 unzip xz-utils; \
    rm -rf /var/lib/apt/lists/*; \
    # The RADV above is built from this Mesa's source, so a new snapshot with another Mesa needs its source there too.
    [ "$(dpkg-query -W -f='${Version}' mesa-vulkan-drivers)" = 25.0.7-2+deb13u1 ]; \
    # As Lemonade's image runs it: uid 10001, its home its install, which the chart replaces with volumes.
    echo 'lemonade:x:10001:10001::/opt/lemonade:/usr/sbin/nologin' >> /etc/passwd; \
    echo 'lemonade:x:10001:' >> /etc/group; \
    install -d -o 10001 -g 10001 -m 700 /run/lemonade; \
    install -d -o 10001 -g 10001 /opt/lemonade /opt/lemonade/.config /opt/lemonade/.config/lemonade /opt/lemonade/.cache \
      /opt/lemonade/.cache/huggingface /opt/lemonade/.cache/lemonade; \
    dpkg --purge apt libapt-pkg7.0 sqv debian-archive-keyring libseccomp2; \
    dpkg --purge --force-remove-essential --force-remove-protected --force-depends bash bsdutils diffutils hostname \
      init-system-helpers sysvinit-utils mawk ncurses-bin ncurses-base login login.defs passwd mount libpam-modules \
      libpam-modules-bin libpam-runtime libpam0g libaudit1 libaudit-common libcap-ng0 libsemanage2 libsemanage-common \
      libsepol2 libdb5.3t64 libsqlite3-0 liblastlog2-2 libsystemd0 libudev1 liblz4-1 libxxhash0 libmount1 libblkid1 \
      libdebconfclient0 tzdata openssl openssl-provider-legacy libllvm19 libz3-4 libedit2 libxml2; \
    rm /usr/lib/x86_64-linux-gnu/libvulkan_lvp.so /usr/share/vulkan/icd.d/lvp_icd.json; \
    rm -rf /etc/apt /var/cache/apt /var/lib/apt /var/cache/ldconfig/aux-cache /var/cache/debconf/*-old /var/log/apt \
      /var/log/alternatives.log /var/log/dpkg.log
COPY --from=radv /out/libvulkan_radeon.so /usr/lib/x86_64-linux-gnu/libvulkan_radeon.so
COPY --from=lemonade /opt/lemonade/lemond /opt/lemonade/lemonade /opt/lemonade/
COPY --from=lemonade /opt/lemonade/resources /opt/lemonade/resources
# Lemonade's license, which its image doesn't carry, from its repository at the release's tag.
ADD --checksum=sha256:dd5babd1918bf0e410747a1a2c4e77ec95273c8a5e128274468e05af26bacd18 \
    https://raw.githubusercontent.com/lemonade-sdk/lemonade/v2026.50.10/LICENSE /usr/share/doc/lemonade/LICENSE
ENV HOME=/opt/lemonade XDG_RUNTIME_DIR=/run/lemonade PATH=/opt/lemonade:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
WORKDIR /opt/lemonade
USER 10001:10001
EXPOSE 13305
CMD ["./lemond", "--host", "0.0.0.0"]
