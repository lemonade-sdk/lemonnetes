# The container images CI, the release, and the scan run, each pinned by tag and digest. Nothing builds
# this file: workflows and scripts read each image from it, and Dependabot's docker ecosystem keeps it
# up to date.
FROM docker.io/moby/buildkit:v0.35.1@sha256:baf6138eb8c37644800c7c913fba051e840ebb9ba13eaf92d92ef9a1712d0b4c
FROM docker.io/anchore/syft:v1.57.2@sha256:e97e20b6e6d1699c60296b66ab337941724f9bd06ac279d893eda89601fc4b2a
FROM docker.io/library/registry:3@sha256:82f6ff4a7f982960c8aa51617fea3aabc485df6e55cce80d22deb1de36f1bc3c
# Never trivy-action, setup-trivy, or Trivy 0.69.4 to 0.69.6, which were compromised.
FROM docker.io/aquasec/trivy:0.76.2@sha256:8f6bb947dbc528902e11f2f5be52f7b519f6a39d5d148f41166f2040499768fb
FROM docker.io/mikefarah/yq:4.54.3@sha256:7834187596ad56fd5a81436114e0b0b9dd54c91bb43946d1f7145b2be5f9c3d2
FROM docker.io/goreleaser/nfpm:v2.49.2@sha256:e99e1949b642d2062086ad5d26e83259ff063ee5e05d7dfec2d031af6d3e9c61
FROM docker.io/artifacthub/ah:v1.26.0@sha256:249378911ce2e67316f011d0a4cb07cf6f47f724a507187d1d8e6e4ca0ace103
FROM ghcr.io/yannh/kubeconform:v0.8.0@sha256:faffaf43f95aa6425306e1ab8d6fcad72acb9049158f38e574c085ea1ec0f64e
FROM quay.io/prometheus/prometheus:v3.17.0-distroless@sha256:733d21052814f68f8d65a336342f7f6e946a9c0575cf5a61da8a5f81dec9dba7
FROM docker.io/rhysd/actionlint:1.7.12@sha256:b1934ee5f1c509618f2508e6eb47ee0d3520686341fec936f3b79331f9315667
FROM ghcr.io/zizmorcore/zizmor:1.33.1@sha256:ecd3ffe6158de1322e05a044ed43749bee12b1dccb7e1a7859bc6ac4b2a1c516
FROM kindest/node:v1.36.4@sha256:099e049362a1526b2db71494e1947aae99bd16290d7c895f2b7ea312e3cbfaed
# The DRA driver with mock GPUs that the gpu-sharing job shares; its chart is the same release's, by commit, in check.yml.
FROM registry.k8s.io/dra-example-driver/dra-example-driver:v0.5.0@sha256:c1488eb51e086bd6b885a667c7d059382844e54e5917a71bcf734c04edfbb62f
FROM docker.io/rancher/k3s:v1.37.4-k3s1@sha256:df13d70f3ae9f8b4fc60516ef6c78d6f7da7367e41016611ed9a7f2e9b804f9a
FROM docker.io/k0sproject/k0s:v1.37.2-k0s.1@sha256:b315f63e2e23430e68c9fcaf14fb13a27413dd92b973c24a4b5272968923a644
FROM docker.io/library/ubuntu:24.04@sha256:73b999393d07f2bf65a40373778a44dc9a6d54ad7718d29247d8ff9413c4d6a8
FROM docker.io/ubuntu/squid:6.6-24.04_beta@sha256:6a097f68bae708cedbabd6188d68c7e2e7a38cedd05a176e1cc0ba29e3bbe029
FROM docker.io/library/fedora:43@sha256:f01112b9a1f1d0504ad962d9adfa401425033f8ab067e0a821904ebdde5b8ca5
FROM docker.io/library/busybox:1.37@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec
FROM docker.io/curlimages/curl:8.17.0@sha256:935d9100e9ba842cdb060de42472c7ca90cfe9a7c96e4dacb55e79e560b3ff40
