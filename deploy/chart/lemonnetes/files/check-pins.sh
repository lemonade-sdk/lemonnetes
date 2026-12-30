# shellcheck shell=sh
# check_pins, which checks each pinned role's files of the model it names, or of every model, as the Lemonade on
# 127.0.0.1:13305 resolves them, against their pins, and returns 2 if any differ, or 3 if some are only missing: in the
# download Job, and in Lemonade's pod before it registers a model's engines.
# check_pins [id] [checked]: each model's files as Lemonade resolves them, or only id's, against their pins. A role
# whose snapshot directory checked, a file of "role root" lines, names was hashed already, so only its file list is compared.
# It returns 2 for files that differ from their pins, 3 for files only missing, and 1 when Lemonade didn't answer, which may
# pass.
# pinned_sums list [option...]: sha256sum -c list, with its options, in the current directory, except that a listed
# path that is there but isn't a regular file fails unread, as sha256sum would block reading a pipe or a device. The other
# files are still hashed, so every one that differs is named.

pinned_sums() {
  pinned_list=$1
  shift
  pinned_odd=$(sed 's/^[0-9a-f]*  //' "$pinned_list" | while IFS= read -r pinned_file; do
    [ ! -e "$pinned_file" ] || [ -f "$pinned_file" ] || printf '%s\n' "$pinned_file"
  done)
  [ -n "$pinned_odd" ] || {
    sha256sum "$@" -c "$pinned_list"
    return
  }
  pinned_status=1
  pinned_rest=$(printf '%s\n' "$pinned_odd" | awk 'NR == FNR { odd[$0]; next } !(substr($0, index($0, "  ") + 2) in odd)' - "$pinned_list")
  [ -z "$pinned_rest" ] || printf '%s\n' "$pinned_rest" | sha256sum "$@" -c - || pinned_status=$?
  printf '%s\n' "$pinned_odd" | sed 's/$/: FAILED/'
  echo "l8s: a pinned path isn't a regular file, so it isn't read"
  return "$pinned_status"
}
check_pins() {
  gone=
  while read -r id role scope pins; do
    [ -z "$1" ] || [ "$id" = "$1" ] || continue
    files=$(curl -q -sf --connect-timeout 5 --max-time 30 -H "Authorization: Bearer ${LEMONADE_API_KEY:-none}" "http://127.0.0.1:13305/v1/models/$id/files?include_paths=true") || {
      echo "l8s: Lemonade didn't list $id's files"
      return 1
    }
    listed=$(printf '%s' "$files" |
      grep -o "\"exists\":true,\"name\":\"[^\"]*\",\"path\":\"[^\"]*\",\"role\":\"$role\"" | sed 's/.*"path":"\([^"]*\)".*/\1/')
    root=$(printf '%s\n' "$listed" | sed -n '1s|^\(.*/snapshots/[^/]*\)\(/.*\)\{0,1\}$|\1|p')
    revision=/etc/lemonade/${pins%.sha256}.revision
    [ -z "$root" ] || [ ! -e "$revision" ] || [ "${root##*/}" = "$(cat "$revision")" ] || {
      echo "l8s: $id's $role is Hugging Face's revision ${root##*/}, but its pin is $(cat "$revision"). Hugging Face's main moved: check the new revision, then update the revision and file pins (see Declare models in the models playbook)."
      return 2
    }
    # Kokoro loads the files its index names as model and voices, from beside the index.
    [ "$scope" = listed ] || listed=$(printf '%s\n' "$listed"; DIR=${listed%/*} perl -MJSON::PP -0777 -ne 'my $i = decode_json($_); print "$ENV{DIR}/$i->{$_}\n" for grep { defined $i->{$_} } qw(model voices)' "$listed" || true)
    # Each listed file, or every file in a listed directory, hidden ones included.
    found=$([ -z "$root" ] || printf '%s\n' "$listed" | while read -r path; do find -L "$path" -type f; done | sed "s|^$root/||" | sort)
    pinned=$(sed 's/^[0-9a-f]*  //' "/etc/lemonade/$pins" | sort)
    [ -n "$root" ] && [ "$found" = "$pinned" ] || {
      # shellcheck disable=SC2086 # each file a word, all on one line
      echo "l8s: $id's $role files are" $found "but its pins list" $pinned
      # Only missing, as while the download Job moves them aside; a file that differs in another role counts first.
      # shellcheck disable=SC2143 # none of the files outside the pins
      [ -z "$(printf '%s\n' "$found" | grep -vxF "$pinned")" ] &&
        ! { [ -z "$found" ] || (cd "$root" && pinned_sums "/etc/lemonade/$pins" --strict --quiet --ignore-missing 2>&1); } |
        grep -q ': FAILED$' || return 2
      gone=yes
      continue
    }
    [ -z "${2:-}" ] || ! grep -qxF "$role $root" "$2" || continue
    (cd "$root" && pinned_sums "/etc/lemonade/$pins" --strict --quiet) || {
      echo "l8s: $id differs from its pins. Check them; each upgrade downloads a file that differs from its pin again."
      return 2
    }
  done < /etc/lemonade/models.txt
  [ -z "$gone" ] || return 3
}
