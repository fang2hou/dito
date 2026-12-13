#!/usr/bin/env bash
# Sourced by certs.sh, install.sh, bundle.sh and dev-runner.sh: turns DITO_CODESIGN_IDENTITY (a certificate name or
# a 40-hex SHA-1) into the SHA-1 of exactly one valid code-signing identity. Signing by that SHA-1 means codesign can
# neither fail as "ambiguous" nor quietly use another certificate that happens to share the name.

signing_is_sha1() { [[ "$1" =~ ^[0-9A-Fa-f]{40}$ ]]; }

# Prints "<SHA-1> <name>" for every valid code-signing identity; arguments name the keychains to search.
# A failing `security` reads as no identities, which is what a CI runner without a keychain identity has.
signing_valid_identities() {
  { security find-identity -v -p codesigning "$@" 2>/dev/null || true; } |
    sed -nE 's/^ *[0-9]+\) ([0-9A-Fa-f]{40}) "(.*)"$/\1 \2/p'
}

# signing_resolve <name or SHA-1> [keychain...]
# Prints "<SHA-1> <name>" of the one valid identity the first argument names. Returns 1 when a name matches nothing,
# leaving the fallback to the caller, and 2 after explaining on stderr when a SHA-1 matches nothing or several valid
# identities share the name.
signing_resolve() {
  local spec=$1 sha1 name matches="" count=0
  shift
  if signing_is_sha1 "$spec"; then
    spec=$(printf '%s' "$spec" | tr '[:lower:]' '[:upper:]')
    while read -r sha1 name; do
      sha1=$(printf '%s' "$sha1" | tr '[:lower:]' '[:upper:]')
      if [[ "$sha1" == "$spec" ]]; then
        printf '%s %s\n' "$sha1" "$name"
        return 0
      fi
    done < <(signing_valid_identities "$@")
    cat >&2 <<EOF
error: no valid code-signing identity has the SHA-1 $spec.
List the valid ones with: security find-identity -v -p codesigning
Set DITO_CODESIGN_IDENTITY to one of them, or unset it to use "dito-dev".
EOF
    return 2
  fi

  while read -r sha1 name; do
    [[ "$name" == "$spec" ]] || continue
    # Without a keychain argument, one identity is listed once per keychain of the search list that holds it.
    [[ $'\n'"$matches" != *$'\n'"$sha1 "* ]] || continue
    matches+="$sha1 $name"$'\n'
    count=$((count + 1))
  done < <(signing_valid_identities "$@")
  if ((count == 1)); then
    printf '%s' "$matches"
    return 0
  fi
  ((count > 1)) || return 1
  {
    printf 'error: %d valid code-signing identities are named "%s", so codesign cannot pick one:\n' "$count" "$spec"
    printf '%s' "$matches" | while read -r sha1 _; do printf '  %s\n' "$sha1"; done
    printf 'Keep the one your permission grants were made with and delete the others (certificate and private key)\n'
    printf 'in Keychain Access, or pin one with DITO_CODESIGN_IDENTITY=<SHA-1>. See .agents/skills/dev-signing/SKILL.md.\n'
  } >&2
  return 2
}
