# shellcheck shell=sh
# Lemonade's registrar, beside it in its pod: each pass, it registers each engine the ConfigMap lists that
# Lemonade lacks, once its model's files match their pins, and unloads each engine it registered that the ConfigMap no
# longer lists, once its open answers end. A new engine waits until those end, so the pod's memory, sized to the engines
# listed, holds no engine past them. It sets max_loaded_models to the engines held at once. It reads Lemonade's own state
# each pass, so a restart of Lemonade's container is repaired by the next. A pass runs at once after a change to the
# ConfigMap's files, the volume's download, or the pod's memory, every 2 s while the last left work, such as an engine
# draining, and otherwise every 10 s, which is how soon it finds a file changed under a model Lemonade serves.
set -u
api=http://127.0.0.1:13305
key="Authorization: Bearer $LEMONADE_API_KEY"
state=/tmp/l8s-register
hub=/var/lib/lemonade/.cache/huggingface/hub
mkdir -p "$state/failed" "$state/checked" "$state/roots" "$state/unverified"
touch "$state/mine"
trap 'exit 0' TERM INT
# shellcheck disable=SC1091 # the chart puts check-pins.sh here
. ./check-pins.sh
# Offline, Lemonade registers a model whose files are already there, then exits 1 saying it can't download them.
register() {
  timeout 30 lemonade import "/etc/lemonade/$1" < /dev/null > "$state/import" 2>&1 || {
    [ $? != 124 ] || echo "l8s: Lemonade didn't answer the import in 30 s" >> "$state/import"
    grep -qxF "Error pulling model: Lemond is in offline mode, models not downloaded" "$state/import" || {
      cat "$state/import"
      echo "l8s: $(sed -n 's/.*"model_name": "\(.*\)".*/\1/p' "/etc/lemonade/$1") didn't register, for the reason Lemonade gives above"
      return 1
    }
  }
}
# Each role of a model file and its repository's directory in Lemonade's cache, named as Lemonade names a Hugging Face
# or ModelScope repository's, by any of the names Lemonade takes for either, and for a model that names no source, by
# Lemonade's default_model_source; none for another source.
repositories() {
  MODEL=$1 SOURCE=${L8S_DEFAULT_MODEL_SOURCE} perl -MJSON::PP -0777 -e 'open my $f, "<", $ENV{MODEL} or die; my $m = decode_json(do { local $/; <$f> });
    my %prefix = (map({ $_ => "models--" } "hf", "huggingface"), map({ $_ => "modelscope--models--" } "ms", "modelscope"));
    my $prefix = $prefix{lc($m->{source} || $ENV{SOURCE})} // exit;
    for my $role (sort keys %{$m->{checkpoints}}) { (my $repo = $m->{checkpoints}{$role}) =~ s/:.*//; $repo =~ s|/|--|g; print "$role $prefix$repo\n" }'
}
# A model's files are checked again whenever its definition, its pins or pinned revisions, the volume's download, or
# any file of its repositories changes, by inode, size, and times; for another source, any file Lemonade resolves it to,
# once registered.
tag() {
  # shellcheck disable=SC2046 # a word for each file
  { cat "/etc/lemonade/$2" $(awk -v model="$1" '$1 == model { revision = $4; sub(/\.sha256$/, ".revision", revision)
      print "/etc/lemonade/" $4, "/etc/lemonade/" revision }' /etc/lemonade/models.txt) \
      /var/lib/lemonade/l8s-download 2>/dev/null
    repositories "/etc/lemonade/$2" > "$state/tagged"
    if [ -s "$state/tagged" ]; then
      while read -r role repo; do
        find -L "$hub/$repo" -type f -exec stat -L -c '%n %i %s %.9Y %.9Z' {} + 2>/dev/null
      done < "$state/tagged"
    else
      curl -q -sf --connect-timeout 5 --max-time 30 -H "$key" "$api/v1/models/$1/files?include_paths=true" | grep -o '"path":"[^"]*"' | cut -d'"' -f4 |
        while read -r path; do find -L "$path" -type f -exec stat -L -c '%n %i %s %.9Y %.9Z' {} + 2>/dev/null; done
    fi
  } | sha256sum | cut -c1-16
}
# Before Lemonade registers a model, each role's files must match their pins in a snapshot of its repository, which
# check_pins then needs Lemonade to resolve to, without hashing them again. A model of another source is checked once
# registered, still before its engines.
precheck() {
  : > "$state/roots.new"
  repositories "$2" > "$state/repositories"
  [ -s "$state/repositories" ] || {
    mv "$state/roots.new" "$state/roots/$1"
    return 0
  }
  absent=
  # shellcheck disable=SC2034 # scope fills read's third field
  while read -r id role scope pins; do
    [ "$id" = "$1" ] || continue
    repo=$(awk -v role="$role" '$1 == role { print $2 }' "$state/repositories")
    # The snapshot this role's files last passed in, which Lemonade resolves them to.
    served=$(awk -v role="$role" '$1 == role { print $2 }' "$state/roots/$1" 2>/dev/null)
    passed=
    missing=
    : > "$state/differ"
    revision=/etc/lemonade/${pins%.sha256}.revision
    for snapshot in "$hub/$repo"/snapshots/*; do
      [ -d "$snapshot" ] || continue
      # Only the pinned revision's, which check_pins requires, not one the download Job fetched before its pin arrives.
      [ ! -e "$revision" ] || [ "${snapshot##*/}" = "$(cat "$revision")" ] || continue
      (cd "$snapshot" && pinned_sums "/etc/lemonade/$pins" --strict > "$state/sums" 2>&1) && passed=$snapshot && break
      grep -v ': OK$' "$state/sums" >> "$state/differ"
      [ "$snapshot" != "$served" ] || grep -q ': FAILED$' "$state/sums" || missing=$snapshot
    done
    # A served snapshot gone whole, as when the download Job moves its repository aside for a new revision.
    [ -n "$missing" ] || [ -z "$served" ] || [ -e "$served" ] || missing=$served
    [ -n "$passed" ] || {
      cat "$state/differ"
      # As while the download Job moves them aside to download them again; the served snapshot stays on record.
      # The other roles are still checked, since a file that differs in any role counts first.
      [ -z "$missing" ] || {
        echo "l8s: $1's $role files are missing from $missing, and none there differs from its pin"
        absent=yes
        continue
      }
      rm -f "$state/roots/$1"
      echo "l8s: $1 differs from its pins: its $role files match them in no snapshot of $hub/$repo. Check them; each upgrade downloads a file that differs from its pin again."
      return 2
    }
    echo "$role $passed" >> "$state/roots.new"
  done < /etc/lemonade/models.txt
  [ -z "$absent" ] || return 3
  mv "$state/roots.new" "$state/roots/$1"
}
last=
idle=0
pending=yes
while :; do
  sleep 2 &
  wait $!
  stamp=$(readlink /etc/lemonade/..data; cat /var/lib/lemonade/l8s-download /etc/l8s-pod/memory-allocated 2>/dev/null)
  idle=$((idle + 1))
  [ -n "$pending" ] || [ "$stamp" != "$last" ] || [ "$idle" -ge 5 ] || continue
  idle=0
  last=$stamp
  pending=yes
  work=
  # Each call to Lemonade answers from its state within seconds, and an unload Lemonade finishes though the call
  # ends, so a bound keeps a request Lemonade never answers from holding up every pass after it.
  # shellcheck disable=SC2015 # either call failing is the else
  listed=$(curl -q -sf --connect-timeout 5 --max-time 30 -H "$key" "$api/v1/models") &&
    health=$(curl -q -sf --connect-timeout 5 --max-time 30 -H "$key" "$api/api/v1/health") || {
    [ $? != 28 ] || echo "l8s: Lemonade didn't answer in 30 s, so the next pass asks again"
    continue
  }
  # Lemonade names a user model without its user. prefix, unless another model has the name.
  registered=$(printf '%s' "$listed" | perl -MJSON::PP -0777 -ne 'for (@{decode_json($_)->{data}}) { $n = $_->{id}; $n = "user.$n" unless $n =~ /^user\./; print "$n\n" }')
  loaded=$(printf '%s' "$health" | perl -MJSON::PP -0777 -ne 'for (@{decode_json($_)->{all_models_loaded}}) { $n = $_->{model_name}; $n = "user.$n" unless $n =~ /^user\./; print "$n ", ($_->{is_busy} ? 1 : 0), "\n" }')
  desired=$(cut -d' ' -f1 /etc/lemonade/engines.txt 2>/dev/null)
  draining=$(printf '%s\n' "$loaded" | while read -r name busy; do
    [ -n "$name" ] && grep -qxF "$name" "$state/mine" && ! printf '%s\n' "$desired" | grep -qxF "$name" && echo "$name $busy"
  done)
  if [ -n "$desired" ]; then
    held=$(( $(printf '%s\n' "$desired" | grep -c .) + $(printf '%s' "$draining" | grep -c .) ))
    if [ "$held" != "$(cat "$state/held" 2>/dev/null)" ]; then
      if curl -q -sf --connect-timeout 5 --max-time 30 -o /dev/null -H "Authorization: Bearer $LEMONADE_ADMIN_API_KEY" -H 'Content-Type: application/json' \
        -d "{\"max_loaded_models\": $held}" "$api/internal/set"; then
        echo "$held" > "$state/held"
      else
        work=yes
      fi
    fi
  fi
  printf '%s\n' "$draining" | while read -r name busy; do
    [ "$busy" = 0 ] || continue
    curl -q -sf --connect-timeout 5 --max-time 30 -o /dev/null -H "$key" -H 'Content-Type: application/json' -d "{\"model_name\": \"$name\"}" "$api/api/v1/unload" &&
      echo "l8s: unloaded $name, which values no longer list, once its answers ended"
  done
  # Each engine it registered while Lemonade keeps its registration or holds it loaded, so a dropped engine loaded again
  # after it unloaded it, as by a request made to Lemonade directly, unloads again, as does one Lemonade stopped listing
  # while the download Job had its files aside.
  { printf '%s\n' "$registered"; printf '%s\n' "$loaded" | cut -d' ' -f1; } | grep -xFf "$state/mine" | sort -u > "$state/mine.new"
  mv "$state/mine.new" "$state/mine"
  # A new engine waits for those to unload; pin checks go on meanwhile.
  adding=yes
  [ -z "$draining" ] || { adding=; work=yes; }
  for path in /etc/lemonade/model-*.json; do
    [ -e "$path" ] || continue
    model=$(sed -n 's/.*"model_name": "\(.*\)".*/\1/p' "$path")
    checked=$(tag "$model" "${path##*/}")
    # Only the model's last check counts: a definition registered before may since have been replaced.
    [ "$(cat "$state/checked/$model" "$state/failed/$model" 2>/dev/null)" != "$checked" ] || continue
    rm -f "$state/checked/$model" "$state/failed/$model"
    # Lemonade refuses a changed recipe or checkpoint under a name it has registered, so the old registration goes
    # first, as in the download Job.
    if had=$(curl -q -sf --connect-timeout 5 --max-time 30 -H "$key" "$api/v1/models/$model"); then
      printf '%s' "$had" | MODEL=$path perl -MJSON::PP -0777 -e '
        my $had = decode_json(<STDIN>); open my $file, "<", $ENV{MODEL} or die; my $want = decode_json(do { local $/; <$file> });
        my $json = JSON::PP->new->canonical;
        exit($had->{recipe} eq $want->{recipe} && $json->encode($had->{checkpoints}) eq $json->encode($want->{checkpoints}) ? 0 : 1)' ||
        timeout 30 lemonade delete "$model" < /dev/null
    fi
    # 2 for files that differ from their pins, 3 for files missing, and 1 when Lemonade didn't register or answer,
    # which the next pass tries again, since only the others can't pass unchanged.
    result=0
    precheck "$model" "$path" || result=$?
    [ "$result" != 0 ] || register "${path##*/}" || result=1
    [ "$result" != 0 ] || check_pins "$model" "$state/roots/$model" || result=$?
    # A check holds only for files that stayed as they were through it, so the tag must be the same after it; a model
    # of another source tags its files only once registered, so its first check comes around once more.
    if [ "$result" = 0 ] && [ "$(tag "$model" "${path##*/}")" = "$checked" ]; then
      echo "$checked" > "$state/checked/$model"
      rm -f "$state/unverified/$model"
    elif [ "$result" = 0 ]; then
      work=yes
      echo "l8s: $model's files changed while they were checked, or it just registered, so the next pass checks them again"
    elif [ "$result" != 2 ] && [ "$result" != 3 ]; then
      work=yes
      echo "l8s: $model's check didn't finish, so the next pass tries again"
    else
      # The tag from before the check, so a file the download Job repairs meanwhile is checked again.
      echo "$checked" > "$state/failed/$model"
      # Lemonade can't unregister an engine, so one whose model's files changed after their check takes Lemonade out of
      # rotation, by its readiness, until they match again. A loaded engine keeps the files it opened, so one whose files
      # are only missing serves on, rather than reload and find them gone.
      serving=$(awk -v model="$model" '$3 == model { print $1 }' /etc/lemonade/engines.txt 2>/dev/null | grep -xFf "$state/mine")
      if [ -n "$serving" ] && [ "$result" = 2 ]; then
        touch "$state/unverified/$model"
        for engine in $serving; do
          curl -q -sf --connect-timeout 5 --max-time 30 -o /dev/null -H "$key" -H 'Content-Type: application/json' -d "{\"model_name\": \"$engine\"}" "$api/api/v1/unload"
        done
        echo "l8s: $model's files changed since their check, so Lemonade takes no requests until they match their pins again"
      elif [ -n "$serving" ]; then
        echo "l8s: $model's engines serve on with the files they opened, and its files are checked again once they change"
      else
        echo "l8s: $model and its engines stay unregistered until its files or pins change"
      fi
    fi
  done
  for marked in "$state/unverified"/*; do
    [ -e "$marked" ] && ! awk -v model="${marked##*/}" '$1 == model { found = 1 } END { exit !found }' /etc/lemonade/models.txt &&
      rm -f "$marked"
  done
  pending=$work
  [ -e /etc/lemonade/engines.txt ] || continue
  # Lemonade's container starts at its own memory, and control resizes it to its engines'; a new engine registers
  # only once the kubelet has given it that, as the pod's annotation from control says, so one that doesn't fit the
  # node waits rather than loads.
  wanted=$(cat /etc/lemonade/memory-mib 2>/dev/null || true)
  allocated=$(cat /etc/l8s-pod/memory-allocated 2>/dev/null || true)
  case $allocated in '' | *[!0-9]*) allocated=0 ;; esac
  fits=yes
  if [ -n "$wanted" ] && [ "$allocated" -lt "$wanted" ]; then
    fits=
    [ "$allocated $wanted" = "$(cat "$state/waited" 2>/dev/null)" ] ||
      echo "l8s: Lemonade's container has $allocated MiB of the $wanted MiB its engines need, so a new engine registers once Kubernetes gives it the rest"
    echo "$allocated $wanted" > "$state/waited"
  fi
  while read -r engine engine_file model model_file; do
    if printf '%s\n' "$registered" | grep -qxF "$engine"; then
      grep -qxF "$engine" "$state/mine" || echo "$engine" >> "$state/mine"
    elif [ -n "$adding" ] && [ -n "$fits" ] && [ "$(cat "$state/checked/$model" 2>/dev/null)" = "$(tag "$model" "$model_file")" ]; then
      if register "$engine_file"; then
        echo "$engine" >> "$state/mine"
        echo "l8s: registered $engine"
      else
        pending=yes
      fi
    fi
  done < /etc/lemonade/engines.txt
done
