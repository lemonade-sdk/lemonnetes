# Security policy

Lemonnetes aims to keep each conversation private to the people, agents, and hosts allowed to see it. Today it protects what [security.md](../docs/security.md) describes, and any way around that is a vulnerability we want to hear about.

## Report a vulnerability

Please report vulnerabilities privately. Don't open a public issue, discussion, or pull request: that discloses the problem before a fix exists.

On this repository's **Security** tab, choose **Report a vulnerability**. This opens a private advisory that only you and the maintainers can see.

Include what you can:

- the release or commit you tested
- your hardware
- what an attacker gains
- steps to reproduce, or a minimal proof of concept
- a fix or mitigation, if you have one

## How reports are handled

The maintainers listed in [GOVERNANCE.md](GOVERNANCE.md#maintainers) handle every report, in its private advisory:

1. A maintainer acknowledges the report within 14 days.
2. They confirm it, reproducing it where they can, and agree its severity with you.
3. They fix it on a private fork of the advisory, with a test that fails without the fix, and merge the fix with the next release.
4. They publish the advisory, with a CVE from GitHub where one applies, once the fixed release is out, on a date agreed with you, and credit you unless you ask not to be named.

The release notes list security fixes under **Security**, from the pull requests labeled `security`.

## Supported versions

Lemonnetes is an experimental prototype, and every release is published on [GitHub Releases](https://github.com/lemonade-sdk/lemonnetes/releases), with its chart and its images on ghcr.io. Only the latest release and `main` are supported: fixes land on `main` and in the next release, and earlier releases aren't patched. Before installing a release, [verify it](../docs/playbooks/lemonade-on-kubernetes.md#verify-a-release).

## Out of scope

- **Upstream components Lemonnetes uses unmodified**, such as K3s, llama.cpp, and Lemonade: report those to their projects. If Lemonnetes's configuration of a component is what makes it exploitable, report it here.
- **AMD hardware, drivers, and firmware:** report through [AMD Product Security](https://www.amd.com/en/resources/product-security.html).
