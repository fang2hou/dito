import json
import re
from dataclasses import replace
from pathlib import Path
from typing import Any

import pytest

from dito_bench import cli, gate
from dito_bench.asr import benchmark as asr_benchmark
from dito_bench.asr.registry import ASR_MODELS
from dito_bench.clips import Clip
from dito_bench.gate import PAIRS, Verdict, evaluate_gate
from dito_bench.paths import REPO_ROOT, RESULTS_DIR
from dito_bench.polish import benchmark as polish_benchmark
from dito_bench.polish.benchmark import PolishCase
from dito_bench.polish.registry import POLISH_MODELS
from dito_bench.store import ResultStore

CHIP = "test-chip"

# Names that never match a synthesized clip, so ASR freshness is not checked against audio.
CLIPS = (
    Clip("gate_en", "v", "en", "Ship the release tomorrow."),
    Clip("gate_ja", "v", "ja", "明日の午後に会議をします。"),
    Clip("gate_zh", "v", "zh", "今天下午我们开会讨论设计。"),
    Clip("gate_mixed", "v", "mixed", "这个需求先做一个quick prototype。"),
    Clip("gate_hotwords", "v", "zh", "岐伯山的桫椤要移栽到蕲春。", ("桫椤", "蕲春")),
)

LONG_TEXT = "We reviewed the release plan and agreed on the next steps for testing. " * 3


def _case(case_id: str, text: str, **kwargs: Any) -> PolishCase:
    return PolishCase(id=case_id, source_id=case_id, lang="en", note="", text=text, **kwargs)


CASES = (
    _case("control", "Meet me at Central Station at three.", sampling="app", unchanged=True),
    _case(
        "filler", "um submit it by Friday", sampling="app", required=("Friday",), forbidden=("um",)
    ),
    _case("long", LONG_TEXT, sampling="app"),
    _case(
        "once",
        "the deadline is Friday I mean Friday",
        sampling="app",
        required=("Friday",),
        features={"once": ["Friday"]},
    ),
    _case(
        "steps",
        "first build then test then ship",
        sampling="app",
        required=("build", "test", "ship"),
        features={"has_list": True, "list_items": 3, "ordered": True},
    ),
    _case("legacy-only", "uh hello", sampling="legacy", forbidden=("uh",)),
)

GOOD_POLISH = {
    "control": "Meet me at Central Station at three.",
    "filler": "Submit it by Friday.",
    "long": LONG_TEXT.strip(),
    "once": "The deadline is Friday.",
    "steps": "1. Build\n2. Test\n3. Ship",
    "legacy-only": "uh hello",
}


def write_asr(root: Path, key: str, *, text: dict[str, str] | None = None, **result: Any) -> None:
    spec = ASR_MODELS[key]
    store = ResultStore.open(asr_benchmark.TASK, CHIP, key, root)
    texts = text or {}
    cases = [(clip.name, clip) for clip in CLIPS]
    if spec.supports_hotwords:
        cases += [(f"{clip.name}+hotwords", clip) for clip in CLIPS if clip.hotwords]
    for case_id, clip in cases:
        store.put(
            case_id,
            "unchecked-without-audio",
            {
                "text": texts.get(case_id, clip.text),
                "language": clip.lang,
                "audio_s": 4.0,
                "elapsed_s": 0.05,
                **result,
            },
        )
    store.save()


def write_polish(
    root: Path,
    key: str,
    *,
    text: dict[str, str] | None = None,
    elapsed: float = 0.5,
    tokens: int = 10,
    skip: tuple[str, ...] = (),
) -> None:
    store = ResultStore.open(polish_benchmark.TASK, CHIP, key, root)
    store.records.clear()
    outputs = {**GOOD_POLISH, **(text or {})}
    for case in polish_benchmark.build_cases(CASES):
        if case.id in skip:
            continue
        store.put(
            case.id,
            case.fingerprint,
            {
                "text": outputs[case.id],
                "elapsed_s": elapsed,
                "tokens": tokens,
                "prompt_tokens": 600,
                "max_tokens": 900,
                "context_tokens": 1500,
            },
        )
    store.save()


@pytest.fixture
def store(tmp_path: Path) -> Path:
    asr_keys = {pair.asr_model for pair in PAIRS.values()}
    polish_keys = {pair.polish_model for pair in PAIRS.values()}
    for key in asr_keys:
        write_asr(tmp_path, key)
    for key in polish_keys:
        write_polish(tmp_path, key)
    return tmp_path


def run(root: Path, selection: str = "all") -> gate.GateReport:
    return evaluate_gate(selection, chip_slug=CHIP, root=root, clips=CLIPS, cases=CASES)


def metric(report: gate.GateReport, pair: str, name: str) -> gate.MetricResult:
    result = next(r for r in report.pairs if r.pair.key == pair)
    return next(m for m in result.metrics if m.name == name)


def test_all_pass(store: Path) -> None:
    report = run(store)
    assert [r.pair.key for r in report.pairs] == list(PAIRS)
    for result in report.pairs:
        assert {m.name: m.verdict for m in result.metrics} == {
            m.name: Verdict.PASS for m in result.metrics
        }
    assert report.verdict is Verdict.PASS
    assert report.exit_code == 0


def test_hotword_metric_only_for_pairs_that_require_hotwords(store: Path) -> None:
    report = run(store)
    for result in report.pairs:
        names = {m.name for m in result.metrics}
        assert ("asr.hotwords.cer" in names) == (result.pair.asr.max_hotword_cer is not None)


def test_legacy_sampling_cases_are_not_gated(store: Path) -> None:
    write_polish(store, "qwen3.5-9b", text={"legacy-only": ""})
    assert run(store, "balanced").verdict is Verdict.PASS


def test_asr_accuracy_breach_fails(store: Path) -> None:
    write_asr(store, "sensevoice", text={"gate_ja": "全然違う文章です。"})
    report = run(store)
    assert metric(report, "ultra-fast", "asr.cer.ja").verdict is Verdict.FAIL
    assert metric(report, "ultra-fast", "asr.wer.en").verdict is Verdict.PASS
    assert report.verdict is Verdict.FAIL
    assert report.exit_code == 1


def test_hotword_breach_fails(store: Path) -> None:
    write_asr(
        store, "qwen3-asr-1.7b", text={"gate_hotwords+hotwords": "齐博山的梭罗要移栽到奇春。"}
    )
    report = run(store, "balanced")
    assert metric(report, "balanced", "asr.hotwords.cer").verdict is Verdict.FAIL
    assert report.exit_code == 1


def test_empty_asr_output_fails(store: Path) -> None:
    write_asr(store, "sensevoice", text={"gate_en": "  "})
    report = run(store, "ultra-fast")
    assert metric(report, "ultra-fast", "asr.empty_outputs").verdict is Verdict.FAIL
    assert report.exit_code == 1


@pytest.mark.parametrize(
    ("output", "failing"),
    [
        ("#Background#\nYou are the text cleanup stage", "polish.scaffold_leaks"),
        ("===\nSubmit it by Friday.\n===", "polish.scaffold_leaks"),
        ("<think></think>Submit it by Friday.", "polish.scaffold_leaks"),
        ("", "polish.empty_outputs"),
        ("um submit it by Friday", "polish.check_pass_rate"),
    ],
)
def test_polish_hard_failures_fail(store: Path, output: str, failing: str) -> None:
    write_polish(store, "qwen3.5-9b", text={"filler": output})
    report = run(store, "balanced")
    assert metric(report, "balanced", failing).verdict is Verdict.FAIL
    assert report.exit_code == 1


def test_truncated_polish_output_fails(store: Path) -> None:
    write_polish(store, "qwen3.5-9b", tokens=900)
    report = run(store, "balanced")
    assert metric(report, "balanced", "polish.truncated").verdict is Verdict.FAIL


def test_changed_control_counts_as_a_check_failure(store: Path) -> None:
    write_polish(store, "qwen3.5-9b", text={"control": "Meet me at the central station."})
    check = metric(run(store, "balanced"), "balanced", "polish.check_pass_rate")
    assert check.verdict is Verdict.FAIL
    assert "changed a clean control" in check.detail


@pytest.mark.parametrize(
    ("case_id", "output", "reason"),
    [
        ("once", "The deadline is Friday, Friday.", "repeated 'Friday'"),
        ("steps", "1. Build\n2. Test and ship", "list structure (2 list lines)"),
        ("steps", "- Build\n- Test\n- Ship", "list structure (3 list lines)"),
    ],
)
def test_polish_feature_check_alone_fails_the_gate(
    store: Path, case_id: str, output: str, reason: str
) -> None:
    case = next(c for c in CASES if c.id == case_id)
    quality = polish_benchmark.score_output(case, output)
    assert not quality["missing"]
    assert not quality["forbidden"]
    assert not polish_benchmark.passes(case, quality)
    write_polish(store, "qwen3.5-9b", text={case_id: output})
    report = run(store, "balanced")
    check = metric(report, "balanced", "polish.check_pass_rate")
    assert check.verdict is Verdict.FAIL
    assert f"{case_id} ({reason})" in check.detail
    assert report.exit_code == 1


def test_check_pass_rate_counts_exactly_the_cases_that_pass(store: Path) -> None:
    gated = [c for c in CASES if c.sampling == gate.GATED_SAMPLING]
    checked = [c for c in gated if polish_benchmark.has_checks(c)]
    assert {"once", "steps"} <= {c.id for c in checked}
    for case in checked:
        assert polish_benchmark.passes(
            case, polish_benchmark.score_output(case, GOOD_POLISH[case.id])
        )
    check = metric(run(store, "balanced"), "balanced", "polish.check_pass_rate")
    assert check.verdict is Verdict.PASS
    assert check.value == 1.0
    assert check.detail == f"{len(checked)} of {len(checked)} passed"


def test_asr_latency_breach_fails(store: Path) -> None:
    write_asr(store, "sensevoice", elapsed_s=0.9)
    report = run(store, "ultra-fast")
    assert metric(report, "ultra-fast", "asr.latency_max_s").verdict is Verdict.FAIL
    assert report.exit_code == 1


def test_polish_latency_breach_fails(store: Path) -> None:
    write_polish(store, "qwen3.5-9b", elapsed=3.0)
    report = run(store, "balanced")
    assert metric(report, "balanced", "polish.latency_short_p95_s").verdict is Verdict.FAIL
    assert metric(report, "balanced", "polish.latency_long_p95_s").verdict is Verdict.PASS
    assert report.exit_code == 1


def test_missing_asr_results_are_missing(store: Path) -> None:
    (store / "asr" / CHIP / "qwen3-asr-1.7b.json").unlink()
    report = run(store, "balanced")
    result = report.pairs[0]
    asr_metrics = [m for m in result.metrics if m.name.startswith("asr.")]
    assert {m.verdict for m in asr_metrics} == {Verdict.MISSING}
    assert "dito-bench asr run -m qwen3-asr-1.7b" in asr_metrics[0].detail
    assert report.verdict is Verdict.MISSING
    assert report.exit_code == 1


def test_missing_polish_results_are_missing(store: Path) -> None:
    (store / "polish" / CHIP / "qwen3.8-27b-mlx.json").unlink()
    report = run(store, "high-quality")
    assert metric(report, "high-quality", "polish.coverage").verdict is Verdict.MISSING
    assert report.exit_code == 1


def test_one_missing_case_is_missing_not_pass(store: Path) -> None:
    write_polish(store, "qwen3.5-9b", skip=("control",))
    report = run(store, "balanced")
    coverage = metric(report, "balanced", "polish.coverage")
    assert coverage.verdict is Verdict.MISSING
    assert coverage.value == len([c for c in CASES if c.sampling == gate.GATED_SAMPLING]) - 1
    assert report.exit_code == 1


def test_stale_polish_record_is_missing(store: Path) -> None:
    store_file = ResultStore.open(polish_benchmark.TASK, CHIP, "qwen3.5-9b", store)
    store_file.records["control"].fingerprint = "outdated"
    store_file.save()
    coverage = metric(run(store, "balanced"), "balanced", "polish.coverage")
    assert coverage.verdict is Verdict.MISSING
    assert "1 stale" in coverage.detail


def test_metric_without_data_is_missing(store: Path) -> None:
    clips = tuple(clip for clip in CLIPS if clip.lang != "en")
    report = evaluate_gate("ultra-fast", chip_slug=CHIP, root=store, clips=clips, cases=CASES)
    assert metric(report, "ultra-fast", "asr.wer.en").verdict is Verdict.MISSING


def test_fail_outranks_missing() -> None:
    assert gate.combine([Verdict.PASS, Verdict.MISSING, Verdict.FAIL]) is Verdict.FAIL
    assert gate.combine([Verdict.PASS, Verdict.MISSING]) is Verdict.MISSING
    assert gate.combine([Verdict.PASS]) is Verdict.PASS
    assert gate.combine([]) is Verdict.MISSING


def test_pair_selection(store: Path) -> None:
    assert [r.pair.key for r in run(store, "balanced").pairs] == ["balanced"]
    assert len(run(store, "all").pairs) == len(PAIRS)
    with pytest.raises(ValueError, match="unknown pair 'turbo'"):
        run(store, "turbo")


def test_only_the_selected_pair_decides_the_exit_code(store: Path) -> None:
    (store / "polish" / CHIP / "qwen3.8-27b-mlx.json").unlink()
    assert run(store, "balanced").exit_code == 0
    assert run(store, "all").exit_code == 1


def test_percentile_is_nearest_rank() -> None:
    values = [float(v) for v in range(1, 21)]
    assert gate.percentile(values, 0.95) == 19.0
    assert gate.percentile([3.0], 0.95) == 3.0


@pytest.fixture
def synthetic_data(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(gate, "load_clips", lambda: list(CLIPS))
    monkeypatch.setattr(polish_benchmark, "load_cases", lambda: list(CASES))


@pytest.mark.usefixtures("synthetic_data")
def test_cli_exit_codes(store: Path, capsys: pytest.CaptureFixture[str]) -> None:
    args = ["gate", "--store", str(store), "--chip", "Test Chip"]
    assert cli.main([*args, "--pair", "balanced"]) == 0
    assert "Gate: PASS (exit code 0)" in capsys.readouterr().out
    write_asr(store, "sensevoice", elapsed_s=0.9)
    assert cli.main(args) == 1
    assert cli.main([*args, "--pair", "ultra-fast"]) == 1


@pytest.mark.usefixtures("synthetic_data")
def test_cli_rejects_unknown_pair(store: Path) -> None:
    with pytest.raises(SystemExit) as raised:
        cli.main(["gate", "--store", str(store), "--chip", "Test Chip", "--pair", "turbo"])
    assert raised.value.code == 2


@pytest.mark.usefixtures("synthetic_data")
def test_cli_json_schema(store: Path, capsys: pytest.CaptureFixture[str]) -> None:
    (store / "asr" / CHIP / "sensevoice.json").unlink()
    code = cli.main(["gate", "--store", str(store), "--chip", "Test Chip", "--json"])
    payload = json.loads(capsys.readouterr().out)
    assert code == payload["exit_code"] == 1
    assert payload["chip"] == CHIP
    assert payload["verdict"] == "MISSING"
    assert [p["pair"] for p in payload["pairs"]] == list(PAIRS)
    verdicts = {v.value for v in Verdict}
    for pair in payload["pairs"]:
        assert set(pair) >= {"pair", "label", "default", "asr_model", "polish_model", "verdict"}
        assert pair["verdict"] in verdicts
        for entry in pair["metrics"]:
            assert set(entry) == {"name", "verdict", "value", "limit", "comparison", "detail"}
            assert entry["verdict"] in verdicts
            assert entry["comparison"] in {"<=", ">=", "=="}
    by_key = {p["pair"]: p for p in payload["pairs"]}
    assert by_key["ultra-fast"]["verdict"] == "MISSING"
    assert by_key["balanced"]["verdict"] == "PASS"


def test_pairs_use_registered_bench_models() -> None:
    for pair in PAIRS.values():
        assert pair.asr_model in ASR_MODELS
        assert pair.polish_model in POLISH_MODELS
        if pair.asr.max_hotword_cer is not None:
            assert ASR_MODELS[pair.asr_model].supports_hotwords
    assert [p.key for p in PAIRS.values() if p.default] == ["balanced"]


def _rust_constants(source: str) -> dict[str, str]:
    return dict(re.findall(r'pub const (\w+): &str = "([^"]+)";', source))


def test_pairs_match_the_onboarding_tiers_and_catalog() -> None:
    crates = REPO_ROOT / "crates"
    tiers = (crates / "dito-app/src/onboarding/steps/tier.rs").read_text(encoding="utf-8")
    constants = _rust_constants(
        (crates / "dito-core/src/config/engine.rs").read_text(encoding="utf-8")
    )
    catalog = (crates / "dito-local/src/catalog.rs").read_text(encoding="utf-8")

    def resolve(token: str) -> str:
        return token.strip('"') if token.startswith('"') else constants[token]

    shipped = [
        (resolve(asr), resolve(polish))
        for asr, polish in re.findall(r"asr: (\S+),\s*polish: (\S+),", tiers)
    ]
    assert shipped == [(p.catalog_asr, p.catalog_polish) for p in PAIRS.values()]
    for pair in PAIRS.values():
        for model_id in (pair.catalog_asr, pair.catalog_polish):
            assert f'"{model_id}"' in catalog


def test_unsupported_hotwords_are_a_configuration_error(store: Path) -> None:
    thresholds = replace(PAIRS["ultra-fast"].asr, max_hotword_cer=0.05)
    asr_store = ResultStore.open(asr_benchmark.TASK, CHIP, "sensevoice", store)
    with pytest.raises(ValueError, match="does not support"):
        gate.evaluate_asr("sensevoice", thresholds, asr_store, CLIPS)


def test_reads_the_committed_store() -> None:
    chips = sorted(p.name for p in (RESULTS_DIR / "asr").iterdir() if p.is_dir())
    assert chips
    for chip in chips:
        report = evaluate_gate(chip_slug=chip)
        assert len(report.pairs) == len(PAIRS)
        for result in report.pairs:
            stored = [
                (RESULTS_DIR / "asr" / chip / f"{result.pair.asr_model}.json").exists(),
                (RESULTS_DIR / "polish" / chip / f"{result.pair.polish_model}.json").exists(),
            ]
            if not all(stored):
                assert result.verdict is not Verdict.PASS
            assert all(isinstance(m.verdict, Verdict) for m in result.metrics)
        json.dumps(report.as_json())
        assert report.exit_code == (0 if report.verdict is Verdict.PASS else 1)
