# Contributing

How a change lands. Setup lives in [IMPLEMENTATION.md](IMPLEMENTATION.md); rules for AI agents live in [AGENTS.md](../AGENTS.md).

## Ground Rules

- The smallest complete change that solves the request; no unrelated cleanup.
- UI changes start in the design and need the owner's approval before code ([adjust the UI](workflow/ui-adjustment.md)).
- No new dependency without a reason the change can't do without.
- Nothing internal: no company or client names, internal hosts or internal documents in code, docs, the design file or sample data.

## Branch Flow

`main` is the only long-lived branch. It is protected: every change reaches it through a pull request that a person reviews and merges.

| Branch | Purpose | Created from | Merges into |
| --- | --- | --- | --- |
| `main` | Integration of finished work and the source of every release | none | none |
| `<type>/<kebab-name>` | One feature or change, for example `feature/menu-bar-icon` or `fix/caret-position` | `main` | `main` |

`<type>` is one of `feature`, `feat`, `fix`, `refactor`, `perf`, `docs`, `design`, `test`, `build`, `ci`, `chore`. A pull request into a topic branch is allowed, so work can be stacked.

Every pull request is squash merged. The pull request title becomes the commit message, so it must be a Conventional Commit.

### Releasing

Releases come from `main` in three channels. Nothing is committed to bump a version: the Release workflow computes each tag from the existing tags and writes the version into `Cargo.toml` only inside the build runner.

| Channel | Tag | Made by | Published |
| --- | --- | --- | --- |
| Alpha | `v<core>-alpha.<N>` | every push to `main` that can change the shipped app (see below) | at once, as a prerelease |
| Beta | `v<core>-beta.<k>` | Run workflow with channel `beta` | at once, as a prerelease |
| Stable | `v<core>` | Run workflow with channel `stable` | as a draft the owner reviews and publishes |

The `paths` list in `.github/workflows/release.yml` names what publishes no Alpha: `docs/`, `bench/`, `pages/`, `assets/readme/`, `.agents/`, the check scripts, the other workflows, Markdown outside `crates/`, and `design/` except the three inputs of the build (`design/asr-templates/`, `design/dmg-background.figcraft` and `design/dmg-layout.dsstore`). Everything else publishes one, so a new build input needs no entry unless it sits in an excluded folder.

The version rules (`scripts/release-version.sh`, tested by `mise run test:release`):

1. The last core is the highest `MAJOR.MINOR.PATCH` among Beta and Stable tags; Alpha tags do not count.
2. The Alpha core is the higher of the `Cargo.toml` workspace core and the last core with its patch raised by one (the `Cargo.toml` core when there is no Beta or Stable yet). `N` is the number of commits on `main` up to the built commit, so it only grows. After `v1.0.0-beta.1`, Alphas are `v1.0.1-alpha.<N>`.
3. A beta cycle is open while the highest Beta core is newer than the last Stable. A Beta uses the open cycle's core, so successive Betas stay on one core until its Stable ships (`v1.0.0-beta.1`, `v1.0.0-beta.2`, then `v1.0.0`); with no open cycle it uses the Alpha core. The `core` input overrides it when it is at least that default, which can start a newer cycle while one is open. `k` is one more than the highest Beta number of that core.
4. A Stable uses the same default core as a Beta (the open cycle's core, otherwise the Alpha core). The `core` input may only move it upward, and a Stable must also be newer than the last Stable.
5. Every new tag must be newer than every existing tag of the channels its own channel accepts (Alpha accepts all three, Beta accepts Beta and Stable, Stable accepts Stable), must not exist yet, and must point at a commit on `main`. A later `v1.0.0-beta.2` is older than an existing `v1.0.1-alpha.<N>` on purpose: Alpha subscribers skip it and never downgrade.

Every Release run, Alpha, Beta, Stable, hand-pushed tag or dry run, waits in one queue (`concurrency` group `release`, `queue: max`, never cancelled), so only one run plans, builds and publishes at a time:

- An Alpha run builds the tip of `main` when it starts, not the commit that queued it. When several pushes queue up, the first run to start builds the newest commit and the others find its Alpha tag and stop.
- Just before creating the tag, the publish job checks it again against freshly fetched tags. When a tag pushed by hand in the meantime makes it invalid (for example an Alpha that is now older than a newly opened beta cycle), the run fails before creating anything; the next push to `main` makes a new Alpha.
- Publishing creates the tag at the built commit, creates a draft release, uploads the DMG and `SHA256SUMS.txt`, and checks their names, sizes and SHA-256 digests. Alpha and Beta are then published as prereleases; Stable stays a draft for the owner to review and publish. If any of these steps fails or the run is cancelled, the job deletes the draft and the tag it created. A failed or cancelled build leaves nothing behind.
- The Pages refresh is a separate job after publishing, so it can be re-run alone. A Stable draft skips it, since drafts are not in the manifest; publishing the draft refreshes Pages through the Release manifest refresh workflow.

Raise the `Cargo.toml` version in a normal pull request only to start a new major or minor line for Alphas; Beta and Stable can also take a `core` input. Alphas keep moving ahead of an open beta cycle, because their core follows the highest Beta or Stable core. A Beta or Stable tag `v*.*.*` pushed by hand is checked with the same ordering rules, built and published for its channel; Alpha tags pushed by hand are refused, since Alphas come only from the workflow. GitHub runs the workflow file of the tagged commit, so a hand-pushed tag works only on a commit that already contains this workflow. Running the workflow with the channel `dry-run` builds the DMG as a 7-day workflow artifact without a tag or a release (see [IMPLEMENTATION.md](IMPLEMENTATION.md) for the secrets and the jobs). The app's `Info.plist` carries only the numeric core (`1.0.0`), since macOS accepts nothing else there; the tag, release title and DMG name keep the full version. A release build's signature differs from your own `dito-dev` builds, so macOS asks for Microphone and Accessibility again when you switch between them.

Every deploy of GitHub Pages regenerates the release manifest `https://fang2hou.github.io/dito/releases/v1.json` with the newest published release of each channel (schema in [IMPLEMENTATION.md](IMPLEMENTATION.md)). The Release workflow refreshes it after publishing, and so does publishing, editing or deleting a release by hand.

## Change Workflow

1. Branch from `main` as `<type>/<kebab-name>`.
2. Implement; the commit hooks run the checks, and `mise run lint` covers everything at once.
3. Commit with Conventional Commits in English, for example `feat(hud): pop the language selector like a tooltip` or `fix(onboarding): put the caret before the placeholder`.
4. Open a pull request into `main` with a Conventional Commit title, using the repository pull request template. `main` is protected; a person reviews and merges.

## Checks

Checks run on your machine at commit time through [prek](https://prek.j178.dev) (`prek.toml`). GitHub Actions independently runs the text checks on every pull request into `main` and every push to `main`, and the fast tests and CI clippy set when their inputs changed; otherwise the Rust checks job is skipped, which counts as passed. Install the hooks once per clone with `mise run hooks:install`.

| Hook | Runs when | Command |
| --- | --- | --- |
| Secret scan, merge-conflict, TOML, JSON, YAML and large-file checks (500 KB, 8 MB for benchmark records under `bench/results/`, or 24 MB for intro films under `assets/intro/`) | every commit | gitleaks and prek built-ins |
| Rust format and tests | Rust, Cargo, mise, scripts/check.sh, compiled design templates or app icon files change | `mise run check` (`scripts/check.sh fast`) |
| Rust clippy | Rust, Cargo, mise, compiled design templates or app icon files change | `mise run lint:rust` |
| Design reference check | `design/sections.toml`, `design/dito.figcraft`, or `.rs`, `.md`, `.py`, `.sh`, `.toml` files change (the suffixes the check scans) | `mise run check:design-refs` |
| Design file check | `design/dito.figcraft`, `design/sections.toml`, `design/language-exceptions.toml` or the check itself changes | `mise run check:design-file` |
| Design file check tests | the check, its two TOML inputs or `messages.toml` change | `mise run test:design-file` |
| Shell lint | `scripts/*.sh` files change | `mise run lint:shell` |
| Release script tests | `scripts/release-version.sh`, `scripts/release-manifest.sh` or their tests change | `mise run test:release` |
| Bench lint, types and tests | `bench/`, mise files or the Rust sources the bench mirrors change | `mise run bench:check` |
| Workflow lint | `.github/workflows/` changes | `mise run lint:actions` |
| Commit message is a Conventional Commit | every commit | `mise run hooks:commit-msg` |

`mise run lint:rust` is the complete local clippy command: it lints the workspace, then again with the `mock` and `screenshots` features so the code behind them is covered. `mise run lint:rust:ci` lints the workspace with the same mock and screenshot coverage, then again without the `screenshots` feature of the app, and, in `dito-runtimes`, only the pure-Rust `nemo` and `prism` features, so the managed workers and shared text code are covered without building llama.cpp, sherpa-onnx or transcribe.cpp. `mise run hooks` runs every hook against all files. Hooks only see what is staged, and `git commit --no-verify` skips them, so do not skip them even though GitHub Actions provides a server-side check.

Workflows live in `.github/workflows` and call `mise run` tasks.

| Workflow | Runs on | Does |
| --- | --- | --- |
| Pull request rules | every pull request, including title edits | Conventional Commit title, branch flow |
| Checks | pull requests into `main` and pushes to `main` | actionlint, shellcheck, release script tests, design reference checks, the design file check and its tests; fast Rust tests and CI clippy when the inputs of the Rust hooks changed |
| Dependency audit | every Monday, or a dispatch | `mise run audit`: RustSec advisories for `Cargo.lock` |
| Pages | pushes to `main` touching `pages/**` or `scripts/release-manifest.sh`, or a dispatch (manual, from Release or from Release manifest refresh) | publishes `pages/` (including `models/v1.json`) and a freshly generated `releases/v1.json` to GitHub Pages |
| Runtimes | pull requests into `main` touching `crates/dito-runtimes`, `crates/dito-local` or `Cargo.lock` | `cargo check` of the app with the native runtimes. It does not link and does not start for app-only changes, so the Alpha build is the first full link; not a required check |
| Release manifest refresh | a release published, edited or deleted | dispatches Pages on `main` |
| Release | pushes to `main` (Alpha), manual dispatch with channel `beta`, `stable` or `dry-run`, and Beta or Stable tags `v*.*.*` pushed by hand; all runs wait in one queue | plans the tag, builds a signed, notarized and stapled DMG, then tags the commit, uploads and verifies a draft release, publishes it for Alpha and Beta (Stable stays a draft) and refreshes Pages in its own job; a dry run keeps a 7-day workflow artifact only |

## Pull Request Descriptions

Every description states:

- **Purpose**: what the change is for.
- **Impact**: what users or code paths are affected.
- **Context**: background, linked design sections or ADRs.
- **Risks**: what could go wrong.
- **Verification**: the checks run, and what was tried in the running app.

## Review Expectations

Reviewers check the requested behavior, scope, compatibility with [ARCHITECTURE.md](ARCHITECTURE.md) and the [ADRs](adr/README.md), that UI matches the approved design section, and that nothing internal or secret is included.
