# Releasing Lemonnetes

For the admins who publish Lemonnetes: after a one-time setup, you release from the browser in three steps.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../docs/assets/release.dark.svg">
  <img alt="1, prepare: a pull request for the pins Dependabot can't update, then the release pull request, with the version and its changes. 2, merge: the run drafts a pre-release, unless Trivy finds a fixable HIGH or CRITICAL vulnerability, cargo-deny denies something in the crates, or a sources.txt is behind. 3, publish: edit and publish the draft, approve the release environment; the run rebuilds every file from the tag, compares it byte for byte with the draft's, then pushes to ghcr.io and attests. 4: merge the manifests pull request, from the manifests-v&lt;version&gt; branch the run pushes." src="../docs/assets/release.light.svg" width="720">
</picture>

## One-time settings

An admin sets each once, before the first release. Each **Check** works in the browser, or with the [GitHub CLI](https://cli.github.com) signed in as an admin.

- **Required checks,** so a pull request that breaks the release can't merge. In **Settings → Rules → Rulesets**, open the branch ruleset for `main`, or create one targeting the default branch. Under **Require status checks to pass**, add **Checks** and **Package the chart, and check the release's files**, the Release workflow's dry run.
  - **Check:** the ruleset lists both, and a pull request's merge box marks both **Required**; or `gh api repos/lemonade-sdk/lemonnetes/rules/branches/main --jq '.[] | select(.type == "required_status_checks") | .parameters.required_status_checks[].context'` lists both.
- **The `release` environment,** or the first release's run creates one with no reviewers. In **Settings → Environments**, choose **New environment** and name it `release`. Tick **Required reviewers**, add the admins who publish, and untick **Allow administrators to bypass configured protection rules**. Under **Deployment branches and tags**, choose **Selected branches and tags**, then **Add deployment branch or tag rule**, with the ref type **Tag** and the pattern `v*`.
  - **Check:** the environment's page lists the reviewers, leaves the bypass box unticked, and shows only the `v*` tag rule; or `gh api repos/lemonade-sdk/lemonnetes/environments/release --jq '[.protection_rules[].type], .can_admins_bypass'` shows `required_reviewers` and `false`, and `gh api repos/lemonade-sdk/lemonnetes/environments/release/deployment-branch-policies --jq '.branch_policies[] | [.name, .type]'` shows only `["v*","tag"]`.
- **A tag ruleset,** so only admins create release tags. In **Settings → Rules → Rulesets**, choose **New ruleset → New tag ruleset**, set **Enforcement status** to **Active**, and add the target **Include by pattern** `v*`. Tick **Restrict creations**, **Restrict updates**, **Restrict deletions**, and **Block force pushes**, and add **Repository admin** to the bypass list.
  - **Check:** the ruleset shows as **Active**, with the target `v*`, the four rules ticked, and **Repository admin** under **Bypass list**; or `gh api repos/lemonade-sdk/lemonnetes/rulesets --jq '.[] | select(.target == "tag") | .id'` prints the ruleset's ID, and `gh api repos/lemonade-sdk/lemonnetes/rulesets/<id> --jq '.enforcement, .conditions.ref_name.include, [.rules[].type], [.bypass_actors[].actor_type]'` shows `active`, `refs/tags/v*`, `creation`, `update`, `deletion`, and `non_fast_forward`, and `RepositoryRole`.
- **Immutable releases.** In **Settings → General → Releases**, tick **Enable release immutability**. It applies only to releases published after it's set.
  - **Check:** the box stays ticked when the page is reloaded; or `gh api repos/lemonade-sdk/lemonnetes/immutable-releases --jq .enabled` prints `true`.
- **Packages.** The first release's run creates `l8s-gateway`, `l8s-docs-fetch`, `l8s-lemonade`, `charts/lemonnetes`, and `charts/lemonnetes-crds` on ghcr.io, linked to this repository, with its `GITHUB_TOKEN`. In the organization's **Settings → Packages → Package creation**, allow members to create public and private packages. An unlinked package of the same name fails the push with 403 after the release is public: delete it, or add this repository with the **Write** role in its **Package settings → Manage Actions access**.
  - **Check:** **Package creation** shows **Public** and **Private** ticked, and the organization's **Packages** tab has none of the five, or each one's **Package settings** shows `lemonnetes` under **Manage Actions access**; or, after `gh auth refresh -s read:packages`, `gh api orgs/lemonade-sdk/packages/container/l8s-gateway --jq .repository.full_name` fails with 404 or prints `lemonade-sdk/lemonnetes`, and so do `l8s-docs-fetch`, `l8s-lemonade`, `charts%2Flemonnetes`, and `charts%2Flemonnetes-crds` in its place.

- **Optional: a Developer ID for the macOS CLI,** so Gatekeeper lets a copy a browser downloaded run. Without one, the CLI stays signed ad hoc, which Homebrew's and curl's copies run with. In **Settings → Secrets and variables → Actions**, add five repository secrets, not the `release` environment's, since the push to main that drafts the release signs it: `APPLE_DEVELOPER_ID_P12`, the Developer ID Application certificate and its key, exported as a `.p12` and base64-encoded; `APPLE_DEVELOPER_ID_PASSWORD`, the `.p12`'s password; and an App Store Connect API key for the notary service, `APPLE_NOTARY_KEY`, the `.p8` file's contents, `APPLE_NOTARY_KEY_ID`, and `APPLE_NOTARY_ISSUER`. The Release workflow's macOS job signs with the hardened runtime and a timestamp, and waits for Apple to notarize each binary; a bare binary can't be stapled, so Gatekeeper asks Apple the first time it runs. Publishing keeps the draft's signature, once the tag's run checks that, without it, the file is the CLI built from the tag.
  - **Check:** the merge's **Build the CLI for macOS** job says nothing of staying signed ad hoc, and `codesign -dvv l8s-macos-arm64` on the draft's file shows `Authority=Developer ID Application: …` and `flags=0x10000(runtime)`.

## 1. Prepare

First, in a pull request of its own, update the pins Dependabot can't, each with its checksum or digest: those CONTRIBUTING's [Pinned versions](CONTRIBUTING.md#pinned-versions) lists under **Dependabot, then by hand** and **By hand**.

Then the release pull request:

1. **Set the version.** Open [Chart.yaml](../deploy/chart/lemonnetes/Chart.yaml) in GitHub's editor, and set `version` to the next release:
   - the next alpha, `0.1.0-alpha.N`, with N one more than the last alpha's, such as `0.1.0-alpha.1` after v0.1.0-alpha, then `0.1.0-alpha.2`;
   - or, once the alphas are done, `0.1.0` itself;
   - raise `0.MINOR.PATCH` only for the release after that, starting its alphas again at `.1`: `0.2.0-alpha.1` if it breaks something, or `0.1.1-alpha.1` for fixes alone.
2. **List the changes.** Write the release's main changes in its `artifacthub.io/changes`, for [Artifact Hub](https://artifacthub.io/docs/topics/annotations/helm/). Mark each `added`, `changed`, `fixed`, or `security`, and start it with `Breaking:` where the [upgrade playbook](../docs/playbooks/upgrade.md) says an install must act. List only those on main since the last release, as `git log v<last version>..main` lists them.
3. **Commit it to a new branch,** which starts a pull request.
4. **Replace the old version** with the new one everywhere in the README and the [playbooks](../docs/playbooks), on that branch: in each `--version` of the chart, each `releases/download/v<version>/` of the CLI, the `--branch v<version>` that the [agents playbook](../docs/playbooks/agents-with-coder.md) clones, and the files and tags that [Verify a release](../docs/playbooks/lemonade-on-kubernetes.md#verify-a-release) names.

**Check:** the pull request changes only Chart.yaml's `version` and `artifacthub.io/changes`, the version strings, and the docs that name the release's new files, and the two required checks pass.

- **Checks** fails if any of them differs from Chart.yaml's version, or if the README or a playbook installs or upgrades from `deploy/chart`, which readers without a clone don't have. It also fails if the new version isn't `0.MINOR.PATCH-alpha.N` or `0.MINOR.PATCH`, or comes before the latest release in SemVer's order: `0.1.0-alpha` < `0.1.0-alpha.1` < `0.1.0-alpha.10` < `0.1.0`.
- **Package the chart, and check the release's files,** the pull request's **Release** run, builds every file the release publishes, and publishes nothing. **Run workflow** on the Release workflow does the same, from any branch.

## 2. Merge

The merge generates the release notes from the pull requests merged since the last release. First, label any that break something `breaking`, security fixes `security`, and fixes `bug`; the rest group by their `area::` label, then `dependencies`. Merge when the checks pass.

**Check:** **Releases** has a draft, `v<version>`, marked **Pre-release**, with notes that start with the prototype warning, and twenty-two files attached:

- **The charts:** `lemonnetes-<version>.tgz`, and its custom resource definitions as a chart of their own, `lemonnetes-crds-<version>.tgz`.
- **The CLI:** `l8s` for Linux, macOS, and Windows, each on amd64 and arm64, each with its SPDX SBOM, `<file>.sbom.spdx.json`.
- **Packages:** the CLI for apt and dnf, `l8s-linux-<arch>.deb` and `.rpm`, on amd64 and arm64.
- **Licenses and sources:** `NOTICES.html`, the licenses of the third-party code in the gateway and the CLI; and `sources-<version>.tar` and `lemonade-sources-<version>.tar`, the source of the docs fetcher's and the slim Lemonade image's copyleft code.
- **`SHA256SUMS`.**

The chart pins the gateway's image, the docs fetcher's, and the slim Lemonade image by digest, each built for amd64 and arm64.

The run drafts nothing:

- **If Trivy finds** a HIGH or CRITICAL vulnerability with a fix in any image or the CLI, or **cargo-deny finds** an advisory, a license, or a source it denies in the crates. Updating the docs fetcher's pins in `deploy/docs-fetch`, the crates in `crates/Cargo.lock`, or the `SNAPSHOT` in `deploy/lemonade/Dockerfile` fixes it; Dependabot proposes the first two.
- **While a sources.txt is behind:** [sources.txt](../deploy/docs-fetch/sources.txt) must list the docs fetcher's image's lxml and Debian packages at their versions, and [deploy/lemonade/sources.txt](../deploy/lemonade/sources.txt) the slim Lemonade image's Debian packages. The run's error names the versions to list.

## 3. Publish

1. **Edit the draft.** Below the warning, above the generated list, say in a few lines what changed for people who run Lemonnetes, or, on the first release, what it includes. For a breaking change, link the [upgrade playbook](../docs/playbooks/upgrade.md), whose steps CI runs, and give the expected downtime, rather than repeating its steps.
2. **Publish.** Keep the warning first and **Set as a pre-release** ticked, then choose **Publish release**.
3. **Approve.** In the **Release** run that starts, choose **Review deployments**, then **Approve and deploy**.

The run builds every file again from the tag, and stops unless each matches the draft's byte for byte. Then it pushes the charts, the gateway's image, the docs fetcher's, and the slim Lemonade image to ghcr.io, and attests them and every file, keylessly, as the Release workflow at the tag. The pull request's run pushes the same images and charts to a registry of its own, and checks each image's digest.

It doesn't run Trivy or cargo-deny again: they passed these same bytes at the draft, and an advisory published since then would only leave a public release without its chart and images. The **Nightly** run reports such advisories in the crates, and the daily **Image scan** in the latest release's images.

**Check:** the run passes. ghcr.io creates a package private the first time a release pushes it, so make each new one public next: in the organization's **Packages**, open it, then **Package settings → Change visibility → Public**, which can't be undone. The release pushes **charts/lemonnetes**, **charts/lemonnetes-crds**, **l8s-gateway**, **l8s-docs-fetch**, and **l8s-lemonade**. Then, on a computer that isn't logged in to ghcr.io:

- The [Quickstart](../docs/playbooks/quickstart.md)'s download URLs answer, which they don't until the release is published: `curl -fsSIL -o /dev/null https://github.com/lemonade-sdk/lemonnetes/releases/download/v<version>/l8s-linux-amd64`, and the same for `l8s-linux-amd64.deb`, `l8s-linux-amd64.rpm`, and `l8s-windows-amd64.exe`;
- `docker pull ghcr.io/lemonade-sdk/l8s-gateway:<version>`, `docker pull ghcr.io/lemonade-sdk/l8s-docs-fetch:<version>`, and `docker pull ghcr.io/lemonade-sdk/l8s-lemonade:<version>` work;
- [Verify a release](../docs/playbooks/lemonade-on-kubernetes.md#verify-a-release) succeeds, its `gh attestation verify` and its `cosign verify-attestation` alike.

**Then move the upgrade playbook to this release.** Checks and upgrade-windows now upgrade from it, so every pull request fails, the manifests pull request below included, until one rewrites [upgrade.md](../docs/playbooks/upgrade.md) to upgrade from it, starting `Bring a v<version> install up to this release.` Merge that one first.

The run then pushes a branch, `manifests-v<version>`, with the formula in `Formula` and the Scoop manifest in `bucket`, each pinning the release's files by SHA-256. Its summary links the pull request to open. Open it, and merge it once its checks pass. To run that job again, delete the branch first: it never pushes over one.

**Check:** `brew install lemonade-sdk/lemonnetes/l8s`, after `brew tap lemonade-sdk/lemonnetes https://github.com/lemonade-sdk/lemonnetes`, installs the new version.

## When something goes wrong

- **Wrong version, before merging:** fix it on the pull request's branch, or close the pull request and delete its branch.
- **Wrong version, after merging:** delete the draft, and prepare again with the version you meant. Don't revert the release pull request.
- **Missing labels:** add them, delete the draft, and re-run the merge commit's **Release** run.
- **A failed Release run after publishing:** follow its error, then re-run the failed jobs. A published release can't change. If the release itself is wrong, or a file built from the tag differs from the draft's, which re-running can't fix, release the next patch.
