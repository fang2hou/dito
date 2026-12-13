---
name: dev-signing
description: Local code-signing identity for Dito development ("dito-dev") — set it up on a new machine with scripts/certs.sh so macOS TCC permissions (microphone, accessibility, input monitoring) stop resetting on every rebuild of cargo run/test or scripts/bundle.sh. Use before any launch that needs real permissions (mise run dev, release:install) from the main checkout or a worktree, when local dev hits permission re-prompts or a permission switch that is on but not honored, when configuring this repo on a new computer, or when touching signing, certs.sh, dev-runner.sh, .cargo/config.toml, or crates/dito-platform permissions.
---

# Dito local dev code signing

## Why

macOS TCC (Privacy & Security grants: microphone, accessibility, input monitoring)
keys each grant off the app's code signature. Unsigned or ad-hoc-signed binaries get
a new signature on every rebuild, so a permission granted yesterday "suddenly
disappears" today — and for unbundled `cargo run` binaries the system lists the
grant under the launching terminal instead of the app.

Fix: a self-signed code-signing identity created once per machine and trusted for
code signing. Binaries are re-signed with it (stable identifier
`com.fang2hou.dito-dev` + stable certificate = stable designated requirement = one
persistent TCC entry for the app and the test binaries).

## One-time setup per machine

```sh
scripts/certs.sh
```

Creates the `dito-dev` identity (RSA 2048, EKU codeSigning, 10 years) in the login
keychain and trusts it for code signing; macOS shows one authorization prompt.
Idempotent — safe to re-run; exits early when the identity already exists.
Nothing persists outside the login keychain: the key (unencrypted) and certificate are
generated as `.pem` files in a temporary directory under `$TMPDIR`, imported, and deleted
with that directory on exit, so the keychain holds the only copy. No `.p12` or `.pem`
exists in any checkout, and the main checkout holds no more signing
state than a worktree. When it has to create the identity it generates a new key
pair, so a re-created identity always has a new fingerprint.

Verify:

```sh
security find-identity -v -p codesigning   # exactly one "dito-dev", with its SHA-1 before the name
```

## How it hooks into the build (already wired, nothing to remember)

- `.cargo/config.toml` sets a cargo runner → `scripts/dev-runner.sh` re-signs the
  fresh binary before every `cargo run` / `cargo test` launch. Unset identity ⇒
  falls back to running unsigned (old behavior) with one stderr hint.
- `scripts/bundle.sh` auto-detects `dito-dev` when `CODESIGN_IDENTITY` is unset;
  exporting a real identity (e.g. `Developer ID Application: …`) still wins.

The runner never signs `target/debug/dito` itself: for the app it signs only the copy
inside the `DitoDev.app` wrapper (check that one as in step 4 of "Before a launch that
needs real permissions"). Every other binary it runs (examples, test binaries) is
signed in place, so check those directly:

```sh
codesign -dr - target/debug/examples/press_shortcut   # designated => identifier "com.fang2hou.dito-dev" and certificate root = H"…"
```

The certificate hash must be identical across rebuilds — that is exactly what keeps
the TCC grant.

## LaunchServices is part of the permission story

- A bare `target/debug/dito` has no Info.plist: macOS silently denies the microphone (no
  usage description, no prompt, nothing in System Settings). `scripts/dev-runner.sh` wraps
  the binary into `<target dir>/bundle/dev-<runner pid>/DitoDev.app` (the dev bundle id
  `com.fang2hou.dito-dev`, the same signing identity as the release bundle) and launches it via
  `open -W -n` so TCC sees a proper app. Each run has a wrapper of its own and stops only the
  instance it started, so several instances (two worktrees, a mock run beside a real one) can
  run and be closed independently; a wrapper left by a runner that died is removed by the next run.
- TCC prompts are attributed to LaunchServices-launched apps. A shell-exec'd binary is
  attributed to its parent terminal, which suppresses mic prompts and even
  "open System Settings" from working. Always launch the app via `open`, never exec the
  inner binary.
- The global-shortcut event tap is an ACTIVE tap (`CGEventTapOptions::Default`) and needs
  **Accessibility only**. Input Monitoring is for listen-only taps; dito must not request it.

## Before a launch that needs real permissions

Run these steps before `mise run dev`, `cargo run -p dito-app` without `--mock`, or
`mise run release:install`, from the main checkout or any worktree. A `--mock --log-sink`
run needs no permissions and can skip them.

Compare SHA-1 fingerprints, never names. Two different certificates can both be called
`dito-dev`, and `codesign -dv` prints only `Authority=dito-dev` for either of them.

1. Read the fingerprint the existing grants are bound to. The authoritative record is the
   `csreq` TCC stored with each grant in `TCC.db`, which needs Full Disk Access to read;
   the app bundles below are a proxy for it, signed by the identity that made the grants
   when nothing has changed since. Dev runs are `com.fang2hou.dito-dev`; the installed app
   (`~/Applications/Dito.app`) is `com.fang2hou.dito`, with grants of its own. A dev wrapper
   exists only while its run is alive, so check first what persists: the primary checkout's
   `target/bundle/Dito.app` (from `mise run release` or `scripts/bundle.sh`), the installed
   app when it came from `release:install`, which signs it with the same identity, or a
   running wrapper:

   ```sh
   app=~/Applications/Dito.app   # or <primary checkout>/target/bundle/Dito.app, or a running <target dir>/bundle/dev-<pid>/DitoDev.app
   codesign -dv --verbose=4 "$app" 2>&1 | grep -E '^(Identifier|Signature|Authority)='
   codesign -dr - "$app"
   # designated => identifier "com.fang2hou.dito" and certificate root = H"<sha1>"
   ```

   A `dito-dev` certificate is self-signed, so its root is the leaf and `H"<sha1>"`
   (lowercase) is the `dito-dev` fingerprint itself. `Signature=adhoc` and a `cdhash H"…"`
   requirement mean an ad-hoc build, whose grants never survive a rebuild. To read the fingerprint from the
   certificate instead:
   `codesign -d --extract-certificates="$TMPDIR/dito-cert-" "$app"` and then
   `openssl x509 -inform DER -in "$TMPDIR/dito-cert-0" -noout -fingerprint -sha1`.

2. List the keychain's `dito-dev` certificates by fingerprint:

   ```sh
   security find-identity -v -p codesigning | grep '"dito-dev"'   # valid identities: SHA-1, then the name
   security find-identity -p codesigning | grep '"dito-dev"'      # also untrusted ones (CSSMERR_TP_NOT_TRUSTED)
   security find-certificate -a -c dito-dev -Z | grep 'SHA-1'      # every certificate of that name, with or without a key
   ```

   Without `-v`, `find-identity` prints two lists, "Matching identities" and "Valid
   identities only", so a valid identity appears twice there; that is not a duplicate.
   `find-certificate -c` matches substrings, so it also lists certificates whose names
   merely contain `dito-dev`.

   Expect exactly one valid identity whose 40 hex digits equal the `H"…"` of step 1,
   ignoring case. The login keychain belongs to the user, not to a checkout, so the main
   checkout and every worktree see the same identities.

3. Act on the result:
   - One valid identity with the same fingerprint: launch. The grants hold in every worktree.
   - One valid identity with another fingerprint (the certificate behind the grants was
     deleted or replaced): the old grants can't be reused unless the exact key and
     certificate are restored from your own backup; the scripts keep none. Re-grant once:
     `tccutil reset All com.fang2hou.dito-dev`, launch, and allow each permission again.
     When `tccutil` fails because no copy of the app is registered, run it while a dev run
     is open, or use the stable copy described under "Worktrees and wrapper paths".
     When the installed app is signed with the old certificate too, do the same for
     `com.fang2hou.dito` and reinstall with `mise run release:install`.
   - Two or more valid `dito-dev` identities: signing by name fails with `ambiguous`, so the
     dev runner and `scripts/bundle.sh` stop before anything launches, and `cargo test`
     binaries fail the same way. The runner's `codesign` fails before its cleanup trap is
     set, so that run's `dev-<pid>` directory stays until the next run removes it. Keep
     the one whose fingerprint step 1 printed and delete the others (certificate and
     private key) in Keychain Access, after checking that no other app you still use was
     signed with them. When none of them matches step 1, keep any one and re-grant as
     above.
   - Listed only without `-v` (`CSSMERR_TP_NOT_TRUSTED`): the key and certificate exist but
     lost their code-signing trust. `scripts/certs.sh` trusts the existing pair again and the
     fingerprint stays the same.
   - None at all: `scripts/certs.sh` (`mise run certs`) creates one with a new fingerprint,
     so re-grant once as above.

4. Launch, then confirm the wrapper of this run carries the expected fingerprint. A
   `dev-signing: identity … not found` line on stderr means the wrapper was left unsigned.

   ```sh
   for app in "${CARGO_TARGET_DIR:-target}"/bundle/dev-*/DitoDev.app; do codesign -dr - "$app"; done
   ```

   Run it from the checkout root. With a `$CARGO_TARGET_DIR` that several worktrees share,
   the glob also lists the live wrappers of the other worktrees; pick this run's by its
   runner pid (`dev-<pid>` is the pid of this run's `scripts/dev-runner.sh`) when that
   matters.

   A permission switch that is on in System Settings while the app still reports it
   missing is a grant bound to an older requirement: reset it with `tccutil` as in step 3
   and allow it again.

### Worktrees and wrapper paths

- The wrapper lives at `<target dir>/bundle/dev-<runner pid>/DitoDev.app`, next to the
  target directory's `debug/dito` (or `release/dito` for `cargo run --release`):
  `<checkout>/target` by default, or `$CARGO_TARGET_DIR` when set, which several
  worktrees may share. Each run copies the fresh binary into a new
  wrapper, signs it with `--identifier com.fang2hou.dito-dev`, starts it with `open -W -n`,
  and deletes its `dev-<pid>` directory when the app exits or the runner gets INT or TERM.
  The next run deletes wrappers whose runner pid is gone.
- The path changes on every run and is gone afterwards. TCC matches a grant on the bundle
  id and the designated requirement (identifier plus certificate fingerprint), not on the
  path or the binary's hash, so any worktree and any target directory keep the grants as long
  as the identity is the same.
- The path matters only while granting. Allowing from the running app (onboarding or the
  Status page) while its run is open is the simplest way. Adding a live wrapper with `+` in
  System Settings stores the same bundle id and requirement as a prompted grant; the catch
  is that the wrapper is deleted when the run ends, so there is then no app left in Finder
  to pick or keep in System Settings, and `tccutil reset` may fail while LaunchServices has
  no registered copy of the app.
- To grant by hand from a stable path:
  1. Start a signed run (`mise run dev`) and leave it open.
  2. Copy its wrapper: `ditto <target dir>/bundle/dev-<pid>/DitoDev.app ~/Applications/DitoDev.app`
     (or `target/bundle/DitoDev.app`).
  3. Check that `codesign -dr - ~/Applications/DitoDev.app` shows the expected `H"…"`.
  4. Add that copy with `+` in System Settings and turn its switch on. To reset first,
     run `tccutil reset` while the dev run is still open, or after the copy has been
     registered with LaunchServices (shown in Finder or added with `+`); a fresh `ditto`
     copy alone may not be registered yet.
  5. Go back to `mise run dev`. Keep the copy at least until the switch is on, and never
     launch it to test later rebuilds: it is a frozen build.
- The scripts make no stable dev path. `mise run release:install` gives a stable one,
  `~/Applications/Dito.app`, but it is the other app (`com.fang2hou.dito`, its own grants
  and data), built from the checkout it is run in; `scripts/bundle.sh` always builds into
  that checkout's `target/`, whatever `CARGO_TARGET_DIR` says. A wrapper copied out with
  `ditto` keeps its signature and grants, but it is a frozen build that the runner neither
  tails nor points at `assets/intro`, so use it only for granting as above.
- Data follows the build profile, not the checkout or the signing: debug builds
  (`cfg!(debug_assertions)` in `crates/dito-core/src/identity.rs`) from every worktree
  share `~/Library/Application Support/com.fang2hou.Dito-dev`, its Keychain items and its
  login item, while release builds use `com.fang2hou.Dito`. So `cargo run --release` through
  the runner is signed as `com.fang2hou.dito-dev` yet reads and writes the installed app's
  `com.fang2hou.Dito`. Pass `--data-dir <dir>` to isolate a worktree's config and history
  (models stay shared, see `docs/IMPLEMENTATION.md`). Mock runs without `--data-dir` use
  `$TMPDIR/dito-mock`.

### Pitfalls

- Every script looks the identity up by name (`grep '"dito-dev"'` over
  `security find-identity`), so a replaced certificate with the same name passes their
  checks while the grants stay bound to the old one. Only the fingerprint comparison above
  catches it.
- `DITO_CODESIGN_IDENTITY` must be a certificate name. A SHA-1 there never matches that
  grep: the dev runner then launches an unsigned wrapper, and `scripts/certs.sh` (also run by
  `release:install`) creates a new certificate whose name is that hash. `scripts/install.sh`
  then passes `CODESIGN_IDENTITY=<sha1>` to `scripts/bundle.sh`, and `codesign` reads it as a
  fingerprint: the app is signed with the original certificate, and a junk certificate named
  after the hash stays in the keychain.
- `scripts/bundle.sh` ignores `DITO_CODESIGN_IDENTITY` and picks up only the literal
  `dito-dev`; `CODESIGN_IDENTITY` goes straight to `codesign --sign`, which takes a name or a
  SHA-1, so `CODESIGN_IDENTITY=<sha1> scripts/bundle.sh` pins one certificate.
- Without a valid identity the dev wrapper runs unsigned and `scripts/bundle.sh` signs
  ad-hoc, as the CI release bundle always is. Their requirement is a cdhash, so every
  rebuild needs new grants.

## Notes and troubleshooting

- Only `cargo run` / `cargo test` go through the runner. Binaries executed directly
  from `target/` (e.g. `./target/debug/examples/press_shortcut`, `./target/debug/dito`)
  stay unsigned and lose their grants on every rebuild — launch them via
  `cargo run …` or `scripts/dev-runner.sh <binary> [args…]` instead.
- Stale grants from the ad-hoc era may still be listed (attributed to the terminal
  or to an old ad-hoc signature): remove them in System Settings → Privacy &
  Security, then grant fresh to Dito once. Unbundled dev runs are listed under
  `dito` (the signed binary), not under the terminal.
- A "codesign wants to access key dito-dev" keychain prompt means the ACL lost
  `/usr/bin/codesign`: `security import` with `-T` sets it, or re-run
  `scripts/certs.sh` after deleting the old identity.
- Identity valid but signing fails with "not trusted": re-trust with
  `security add-trusted-cert -p codeSign -k ~/Library/Keychains/login.keychain-db <cert.pem>`.
- Cert expiry (10y) or compromise: delete the cert + key in Keychain Access, remove
  trust (export with `security find-certificate -c dito-dev -p > cert.pem`, then
  `security remove-trusted-cert cert.pem` — it takes the cert file, not a keychain),
  re-run `scripts/certs.sh`. The new certificate has a new fingerprint, so the old grants
  no longer match: reset and re-grant as in step 3 of "Before a launch that needs real
  permissions"; after that they persist again.
- Override the identity name with `DITO_CODESIGN_IDENTITY` (default `dito-dev`);
  `scripts/certs.sh`, `scripts/dev-runner.sh` and `scripts/install.sh` honor it. It takes a
  name, never a SHA-1 (see Pitfalls).
- After `scripts/certs.sh` exits, the private key exists only in the machine's login
  keychain (its temporary `.pem` files are deleted on exit) — no secrets in the repo;
  every machine issues its own cert.
