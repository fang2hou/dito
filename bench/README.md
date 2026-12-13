# dito-bench

Local benchmark harness for the models Dito can run: speech recognition (ASR) and text polishing. It runs on Apple Silicon and compares accuracy and speed on the same inputs.

Results are stored per model, so adding a model or changing one input only runs what is new. Earlier measurements and conclusions are in [FINDINGS.md](FINDINGS.md).

## Quick start

All commands run from the repository root through [mise](https://mise.jdx.dev). `mise install` provides Python, uv and ruff at the pinned versions.

```bash
mise run bench:sync                      # install the Python environment (first time, and after dependency changes)
mise run bench clips                     # synthesize the test clips with macOS `say`
mise run bench asr list                  # known models, whether weights are downloaded, recorded results
mise run bench asr run                   # run missing or stale cases for the default model set
mise run bench asr report                # print stored results; runs no model
```

Anything after `mise run bench` is passed to `dito-bench`. The first run of a model downloads its weights from Hugging Face (about 6.5 GB for the default ASR set).

## How results are stored

```
results/<task>/<chip>/<model>.json      task: asr or polish; chip: for example apple-m4-pro
```

- Each file holds one record per case, plus the weights identity, chip, memory, macOS, Python and package versions. It never contains a host or user name.
- A record is fresh when its fingerprint matches. For ASR the fingerprint covers the clip audio hash and the hotwords. For polish it covers the exact system prompt, the input text and the token limit.
- `run` executes only missing or stale cases. If the weights on disk changed (a new Hugging Face revision, or different file sizes for local models), all records of that model are dropped. `--refresh` reruns everything.
- Error rates are computed at report time from the stored text and the clip definitions, so fixing a reference text needs no rerun.
- Results are kept per chip because speed is hardware specific. `--chip "Apple M4 Pro"` reads another machine's results.
- Only synthetic inputs are stored, and the result files are meant to be committed. The commit hooks accept a result file up to 8 MB; store results, not intermediate files. Microphone recordings stay in the git-ignored `recordings/`.

## Commands

```bash
mise run bench asr run -m qwen3-asr-1.7b            # one model
mise run bench asr run --refresh                    # rerun every case
mise run bench asr report --markdown                # Markdown tables, for docs
mise run bench asr compare recordings/<file>.wav    # transcribe any file with several models (not stored)
mise run bench asr download r2t2                    # fetch weights without running
mise run bench polish list | run | report           # same workflow for polish models
mise run bench intent run -v base -s train test --layers all   # voice command intent routing (see INTENT.md): probe runs into cache/intent/
mise run bench intent fit | export | parity         # fit heads on the runs, write the .heads files into crates/dito-core/src/intent/heads/, check the app path against numpy
mise run bench intent decide -m qwen3.5-4b "text"   # one decision through the app path (intent_decide)
mise run bench intent summary | confusion | oof | efficiency | sweep | order | errors | charts   # tables and charts, no model needed
mise run bench intent all                           # regenerate every intent artifact in results/intent/<chip>/
mise run bench record --seconds 5 --note "test"     # record into recordings/
mise run bench:notebook                             # JupyterLab on notebooks/
```

## Release quality gate

`dito-bench gate` checks the three local model pairs that onboarding offers against release thresholds, using only stored results. It runs no model; run `asr run` and `polish run` for the pair's models first.

```bash
mise run bench gate                          # every pair, this machine's chip
mise run bench gate --pair balanced          # one pair: ultra-fast, balanced, high-quality or all
mise run bench gate --chip "Apple M5 Pro"    # another machine's committed results
mise run bench gate --json                   # structured report for scripts
mise run bench gate --store /path/to/results # another results folder
```

Each metric is PASS, FAIL or MISSING. A pair passes only when every metric passes, and the command exits with 0 only when every selected pair passes. Any FAIL or MISSING exits with 1; an unknown pair exits with 2. MISSING means the gate cannot judge: the model has no results for this chip, a case has no record, or its record is stale (the prompt or clip changed since it was measured). ASR records count as fresh when the synthesized clip audio is absent, as in `asr report`, and the coverage detail says how many were not checked. An unmeasured pair never passes.

The pairs follow `crates/dito-app/src/onboarding/steps/tier.rs` and `crates/dito-local/src/catalog.rs`; a test fails when they drift apart.

| Pair | Bench ASR key | Bench polish key | App catalog IDs |
| --- | --- | --- | --- |
| `ultra-fast` | `sensevoice` | `qwen3.5-2b` | `sensevoice-small`, `qwen3.5-2b-instruct` |
| `balanced` (default) | `qwen3-asr-1.7b` | `qwen3.5-9b` | `qwen3-asr-1.7b`, `qwen3.5-9b-instruct` |
| `high-quality` | `qwen3-asr-1.7b` | `qwen3.8-27b-mlx` | `qwen3-asr-1.7b`, `qwen3.8-27b-instruct` |

The bench runs Qwen3-ASR through MLX while the app runs the Q8_0 GGUF through llama.cpp, and it has only the MLX 4-bit conversion of Qwen3.8 27B while the app runs the UD-Q4_K_M GGUF. Results for those keys estimate the app; they do not measure the shipped files.

ASR metrics, over the clips in `data/clips.json`:

| Metric | Ultra fast | Balanced | High quality |
| --- | --- | --- | --- |
| `asr.coverage`: every clip (and its hotword case, where hotwords are required) has a fresh record | all | all | all |
| `asr.empty_outputs` | 0 | 0 | 0 |
| `asr.wer.en`, `asr.cer.ja`, `asr.cer.zh`: mean error | at most 0.10 | at most 0.10 | at most 0.10 |
| `asr.cer.mixed`: mean error | at most 0.30 | at most 0.10 | at most 0.10 |
| `asr.hotwords.cer`: hotword clips with hotwords | not gated | at most 0.05 | at most 0.05 |
| `asr.latency_max_s`: slowest clip | 0.5 s | 1.5 s | 1.5 s |

Clips with hotwords are left out of the per-language error: they are built to trigger homophone mistakes, which every model makes without hotwords (see [FINDINGS.md](FINDINGS.md)). They count toward coverage, empty outputs and latency.

Polish metrics, over the cases in `data/polish_cases.json` that use the app's sampling profile (`app`); `legacy` cases are kept for comparison and not gated. Checks are scored again at gate time, as `polish run` does for stored records.

| Metric | Ultra fast | Balanced | High quality |
| --- | --- | --- | --- |
| `polish.coverage`: every gated case has a fresh record | all | all | all |
| `polish.empty_outputs` | 0 | 0 | 0 |
| `polish.scaffold_leaks`: prompt sections, `===` fences, vocabulary or style tags, think or chat-template tokens | 0 | 0 | 0 |
| `polish.truncated`: output reached its token limit | 0 | 0 | 0 |
| `polish.check_pass_rate`: the case passes, as `polish report` scores it (required facts kept, forbidden words removed, no term repeated that must appear once, the expected list structure, clean controls unchanged) | at least 0.90 | at least 0.93 | at least 0.95 |
| `polish.latency_short_p95_s`: inputs up to 120 characters | 1.0 s | 2.5 s | 6.0 s |
| `polish.latency_long_p95_s`: longer inputs | 6.0 s | 12.0 s | 30.0 s |

Percentiles use the nearest rank, so each one is a measured value. Latency ceilings apply to the chip being gated; they are sized for the Apple M5 Pro, the chip with committed results.

How the thresholds were chosen, from the results committed for `apple-m5-pro`:

- SenseVoice measures WER 0.067 (en), CER 0.074 (ja), 0.027 (zh) and a mixed mean of 0.27, with a slowest clip of 0.073 s. The 0.10 ceiling allows about one word or two to three characters of error per clip. The mixed ceiling of 0.30 is looser for the fast pair only: SenseVoice writes English words inside Japanese as katakana (`ja_en_mix_01` CER 0.54), a known limit of that pair.
- Qwen3-ASR 1.7B has no stored results yet. FINDINGS.md reports it correct on 5 of 5 clips and on every hotword term, at 0.32 to 0.49 s per clip in the app on an M4 Pro, so the stricter mixed and hotword ceilings and a 1.5 s latency ceiling hold it to that.
- Qwen3.5 9B passes 80 of 84 fresh checked cases (0.952), with a short-input p95 of 1.71 s and a long-input p95 of 8.87 s, no empty output, no leak and no truncation. 48 of its 132 gated records are stale (the Slack and agent presets changed after it was measured), so `balanced` is MISSING until it is rerun.
- [POLISH_PROMPT.md](POLISH_PROMPT.md) reports the escape cases passing 51 of 54 runs on 2B and 52 of 54 on 9B. The pass-rate floors leave a few points of headroom for sampling noise and rise with model size. The 2B and 27B latency ceilings scale the 9B measurements by model size; neither model has stored results yet.

## Adding a model

1. ASR: write an adapter in `src/dito_bench/asr/` that implements `AsrModel` (see `asr/base.py`), or reuse one. Add an `AsrSpec` to `ASR_MODELS` in `asr/registry.py` with the weights source and the runtime packages.
2. Polish: add a `PolishSpec` to `POLISH_MODELS` in `polish/registry.py`. A GGUF or MLX model needs no new adapter.
3. Run `mise run bench asr run -m <key>`. Existing models are not rerun.

Add a runtime's Python package to the matching extra in `pyproject.toml` (`sherpa`, `mlx`, `llama`), then run `mise run bench:sync`.

Packages come from `https://pypi.flatt.tech/simple/`, which `uv.toml` sets as the default index and `uv.lock` records. This index is required: keep it when adding dependencies or regenerating the lock file.

## Test data

- `data/clips.json`: clips and their reference text. Clips with `hotwords` also run as a second case with those hotwords for models that support them.
- `data/polish_cases.json`: dirty dictation text for the polish models. Optional `wordbook` terms are passed as the reference vocabulary. Cases carry a `group`; `polish run` and `polish report` take `--group` to work on one group, such as `think-dictation` (see [POLISH_PROMPT.md](POLISH_PROMPT.md)).
- `data/intent/test.json`: the frozen intent test set, 600 spoken command instructions (200 per language) with gold intents and an instruction card. The cards give the rewrite and translate arguments.
- `data/intent/train/*.json`: the intent training set; cases that repeat or nearly repeat a test case are dropped at load time.
- `data/intent/GUIDE.md`: the one guide for both intent sets: intents, rules, fields, counts and quality bar.
- The prompt in `src/dito_bench/polish/prompts.py` mirrors `crates/dito-core/src/prompts.rs`: the scaffold, the demonstration turns and the default rules of each language. Keep them identical; a change makes stored polish results stale.
- Clip texts, prompts and polish inputs are Japanese, Chinese and English on purpose. They are test data, not documentation.

## Development

```bash
mise run bench:test      # unit tests
mise run bench:lint      # ruff check, ruff format --check, ty check
mise run bench:format    # ruff autofix and format
```

Layout:

```
src/dito_bench/   package: cli, store, sync, clips, metrics, gate, asr/, polish/, intent/
data/             clip definitions, polish cases (committed)
data/intent/      intent test.json, train/ and GUIDE.md (committed)
results/          stored benchmark results, intent fit reports and charts included (committed)
notebooks/        interactive playgrounds
tests/            unit tests for the store, metrics, prompts, weights identity, the quality gate and the intent package
audio/            synthesized clips (git-ignored)
models/           downloaded weights (git-ignored)
recordings/       microphone recordings (git-ignored)
cache/            intent probe runs: option logits, timings and hidden states (git-ignored, local only)
```

The intent package is split by role (details in [INTENT.md](INTENT.md)):

```
src/dito_bench/intent/
  data.py         cases, loading, validation, the near-test filter
  prompts.py      router prompt variants
  stats.py        probabilities, metrics, McNemar
  models.py       model keys and where their GGUF files are
  locations.py    chip, cache folder, results folder
  probe/          runner (the intent_probe example) and the run cache
  train/          heads, fit, fit report, export, the .heads format, parity with the app path
  experiments/    prompt sweep, option order, efficiency, rounds, learning curve, errors
  report/         tables, summary, confusion, out-of-fold errors, charts
  pipeline.py     `intent all`
```

Only `train/` produces something the app ships. The rest reads runs and fit reports and writes tables.

### Intent heads

The heads under `crates/dito-core/src/intent/heads/` are committed build inputs: a build of the app never refits, and the bench is not needed to build it. To refit (new training data, a new router prompt, another GGUF file):

```bash
mise run bench intent all      # probes what is missing, fits, exports the heads, checks parity, rewrites results/intent/<chip>/
mise run bench intent fit      # only the fit reports, from the stored probe runs
mise run bench intent export   # only the .heads files, from the stored probe runs
cargo test -p dito-local --lib intent   # the heads match the catalog files and the router prompt
```

Commit the changed `.heads` files and `results/intent/<chip>/` together. `cache/intent/` is local only: it holds several GB of probe runs and is rebuilt from the models in Dito's model folder when missing. A run is valid while its stored requests equal the current ones, which come from the case texts and the prompt, so moving a data file does not invalidate the cache.

## Polish prompt exploration

`notebooks/prompt_escape.py` measures how a prompt construction holds up when the dictated text looks like a request: an instruction to translate, a question, a correction, a sentence with words of another language. It runs the cases in `data/prompt_escape_cases.json` on the 2B, 4B and 9B polish models, rendered and sampled as the app does. See [POLISH_PROMPT.md](POLISH_PROMPT.md) for the findings and the construction Dito ships.

## Haas-ja exploration

`haas-ja` is an opt-in Japanese-only model using a community mixed INT4/INT8 ONNX conversion through the existing sherpa-onnx CPU runtime. Run `mise run bench asr run -m haas-ja`. See [HAAS_JA.md](HAAS_JA.md) for M5 Pro CPU and MLX Metal measurements, quantized formats, limitations and reproduction commands.
