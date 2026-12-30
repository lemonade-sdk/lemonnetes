# shellcheck shell=sh
# With hostKinds, the download Job packs each image the registry lacks, for its push container:
# each pinned file as one uncompressed layer at the cache's layout, and each build as one, with
# fixed names, times, and owners, so the same files always make the same image.

registry=https://l8s-registry.${L8S_NAMESPACE}.svc:5000
pack=/var/lib/lemonade/l8s/pack
rm -rf "$pack"
mkdir -p "$pack"
case $(uname -m) in aarch64) arch=arm64 ;; *) arch=amd64 ;; esac
next=0
# shellcheck disable=SC2086 # the list's name, which the chart gives, has no space
while read -r kind path name pins; do
  code=$(curl -q -s -o /dev/null -w '%{http_code}' --retry 30 --retry-delay 2 --retry-connrefused --cacert /etc/l8s-registry/ca.crt \
    -H 'Accept: application/vnd.oci.image.manifest.v1+json' "$registry/v2/${path%:*}/manifests/${path##*:}") ||
    { echo "l8s: the registry didn't answer for $path"; exit 1; }
  case $code in
    200) echo "l8s: the registry has $path"; continue ;;
    404) ;;
    *) echo "l8s: the registry answered $code for $path"; exit 1 ;;
  esac
  out=$pack/$next
  next=$((next + 1))
  mkdir -p "$out"
  printf '%s\n' "$path" > "$out/ref"
  if [ "$kind" = model ]; then
    root=$HOME/.cache/huggingface/hub
    revision=$(cat "$root/$name/refs/main")
    set -- "$name" "$name/refs" "$name/refs/main"
    tar --format=gnu --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner --mode=u=rwX,go=rX --no-recursion \
      -C "$root" -cf "$out/0.tar" "$@"
    layer=1
    while read -r sha256 file; do
      # Lemonade may find a pinned file in an earlier snapshot than refs/main's; the layer puts it in refs/main's.
      source=
      for snapshot in "$revision" $(ls "$root/$name/snapshots"); do
        [ -f "$root/$name/snapshots/$snapshot/$file" ] &&
          printf '%s  %s\n' "$sha256" "$file" | (cd "$root/$name/snapshots/$snapshot" && sha256sum --strict --status -c -) &&
          { source=$snapshot; break; }
      done
      [ -n "$source" ] || { echo "l8s: no snapshot of $name holds $file as pinned"; exit 1; }
      set -- "$name" "$name/snapshots" "$name/snapshots/$source"
      directory=$name/snapshots/$source
      for part in $(dirname "$file" | tr / ' '); do
        [ "$part" = . ] && break
        directory=$directory/$part
        set -- "$@" "$directory"
      done
      tar --format=gnu --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner --mode=u=rwX,go=rX --no-recursion \
        --transform "s|^$name/snapshots/$source|$name/snapshots/$revision|" \
        -C "$root" -cf "$out/$layer.tar" "$@" "$name/snapshots/$source/$file"
      layer=$((layer + 1))
    done < "/etc/lemonade/$pins"
  else
    layer=0
    for directory in $(printf '%s\n' "$name" | tr , ' '); do
      tar --format=gnu --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner --mode=u=rwX,go=rX \
        -C "$HOME/.cache/lemonade/bin" -cf "$out/$layer.tar" "$directory"
      layer=$((layer + 1))
    done
  fi
  diffs=$(layer=0; while [ -e "$out/$layer.tar" ]; do
    printf '"sha256:%s"\n' "$(sha256sum "$out/$layer.tar" | cut -d' ' -f1)"
    layer=$((layer + 1))
  done | paste -sd,)
  printf '{"architecture":"%s","os":"linux","rootfs":{"type":"layers","diff_ids":[%s]}}' "$arch" "$diffs" > "$out/config.json"
  echo "l8s: packed $path"
done < /etc/lemonade/${L8S_LIST}
