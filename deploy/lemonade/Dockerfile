# Lemonade's server, from the release values.yaml pins, without the compiler and the rest of Ubuntu its image holds:
# docker build -t l8s-lemonade deploy/lemonade
# Lemonade's lemond, its CLI, and its resources, on Debian with what Lemonade runs (sh, tar, unzip, xz, and lscpu), what
# the chart's scripts run (curl, Perl's JSON::PP, and coreutils), GCC's libatomic, which whisper.cpp's ROCm build
# loads, and the Vulkan loader and Mesa's drivers, which llama.cpp's Vulkan builds load. Engines arrive as the builds
# the download Job installs, so none is here.
FROM ghcr.io/lemonade-sdk/lemonade-server:v2026.50.10@sha256:6a959323c77724c39a362edf6bc08ecf88878e5fc4f54e185c75c222555a855c AS lemonade

FROM docker.io/library/debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# Packages come from one moment of Debian's snapshot archive, its security updates included, so a rebuild installs the
# same versions. That's HTTP, since the image has no CA certificates yet, and apt checks the snapshot's signature. Then
# apt goes, so the image has no package manager, only dpkg's records, which scanners and SBOMs read, and so do the
# packages of Debian's base image that no program here loads or runs: bash, PAM, systemd's libraries, shadow's login
# and passwd, and the like, whose dependents (util-linux, for lscpu, and perl-base) run without them here. Perl's
# modules come without the rest of Perl, since the chart's scripts need only JSON::PP.
ARG SNAPSHOT=20261216T000000Z
RUN sed -i -e "s|^URIs: http://deb.debian.org/debian\$|URIs: http://snapshot.debian.org/archive/debian/$SNAPSHOT|" \
      -e "s|^URIs: http://deb.debian.org/debian-security\$|URIs: http://snapshot.debian.org/archive/debian-security/$SNAPSHOT|" \
      /etc/apt/sources.list.d/debian.sources; \
    echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot; \
    apt-get update; \
    apt-get upgrade -y; \
    apt-get install -y --no-install-recommends ca-certificates curl libatomic1 libdrm-amdgpu1 libgomp1 libvulkan1 mesa-vulkan-drivers \
      perl-modules-5.40 unzip xz-utils; \
    rm -rf /var/lib/apt/lists/*; \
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
      libdebconfclient0 tzdata openssl openssl-provider-legacy; \
    rm -rf /etc/apt /var/cache/apt /var/lib/apt /var/cache/ldconfig/aux-cache /var/cache/debconf/*-old /var/log/apt \
      /var/log/alternatives.log /var/log/dpkg.log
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
