"""Release quality gate for the local model pairs onboarding offers.

The gate reads only the result store; it never runs a model. Every metric of a pair is PASS, FAIL
or MISSING, and a pair passes only when every metric passes. A model without results, a case
without a fresh record, or a metric with no data is MISSING, so an unmeasured pair never passes.
"""

import math
from collections.abc import Callable, Iterable, Mapping, Sequence
from dataclasses import dataclass, field
from enum import StrEnum
from pathlib import Path
from typing import Any

from .asr import benchmark as asr_benchmark
from .asr.registry import get_asr_spec
from .clips import Clip, load_clips
from .metrics import score
from .paths import RESULTS_DIR
from .polish import benchmark as polish_benchmark
from .polish.benchmark import PolishCase
from .polish.prompts import FENCE
from .store import ResultStore

GATED_SAMPLING = "app"
SHORT_INPUT_MAX_CHARS = 120

# Prompt structure and chat-template tokens that must never reach the user's text.
SCAFFOLD_MARKERS = (
    FENCE,
    "#Background#",
    "#Purpose#",
    "#Constraints#",
    "#Style#",
    "#Vocabulary#",
    "#Outputs#",
    "<reference_vocabulary>",
    "</reference_vocabulary>",
    "<style_examples>",
    "</style_examples>",
    "<think>",
    "</think>",
    "<|im_start|>",
    "<|im_end|>",
)


class Verdict(StrEnum):
    PASS = "PASS"
    FAIL = "FAIL"
    MISSING = "MISSING"


@dataclass(frozen=True, slots=True)
class AsrThresholds:
    max_error: Mapping[str, float]
    max_latency_s: float
    max_hotword_cer: float | None = None


@dataclass(frozen=True, slots=True)
class PolishThresholds:
    min_check_pass_rate: float
    max_short_latency_p95_s: float
    max_long_latency_p95_s: float


@dataclass(frozen=True, slots=True)
class Pair:
    key: str
    label: str
    asr_model: str
    polish_model: str
    catalog_asr: str
    catalog_polish: str
    asr: AsrThresholds
    polish: PolishThresholds
    default: bool = False
    note: str = ""


_STRICT_ASR_ERROR = {"en": 0.10, "ja": 0.10, "zh": 0.10, "mixed": 0.10}
_QWEN3_ASR_1_7B = AsrThresholds(_STRICT_ASR_ERROR, max_latency_s=1.5, max_hotword_cer=0.05)
_QWEN3_ASR_NOTE = (
    "The app runs the ggml-org Q8_0 GGUF of Qwen3-ASR-1.7B through llama.cpp; the bench key runs "
    "the original Qwen weights through MLX, so accuracy and latency estimate the app's."
)

PAIRS: dict[str, Pair] = {
    pair.key: pair
    for pair in (
        Pair(
            "ultra-fast",
            "Ultra fast",
            asr_model="sensevoice",
            polish_model="qwen3.5-2b",
            catalog_asr="sensevoice-small",
            catalog_polish="qwen3.5-2b-instruct",
            asr=AsrThresholds(
                {**_STRICT_ASR_ERROR, "mixed": 0.30},
                max_latency_s=0.5,
            ),
            polish=PolishThresholds(
                min_check_pass_rate=0.90, max_short_latency_p95_s=1.0, max_long_latency_p95_s=6.0
            ),
            note=(
                "SenseVoice has no hotwords and writes English words inside Japanese speech as "
                "katakana, so the mixed-language ceiling is looser than the other pairs."
            ),
        ),
        Pair(
            "balanced",
            "Balanced",
            asr_model="qwen3-asr-1.7b",
            polish_model="qwen3.5-9b",
            catalog_asr="qwen3-asr-1.7b",
            catalog_polish="qwen3.5-9b-instruct",
            asr=_QWEN3_ASR_1_7B,
            polish=PolishThresholds(
                min_check_pass_rate=0.93, max_short_latency_p95_s=2.5, max_long_latency_p95_s=12.0
            ),
            default=True,
            note=_QWEN3_ASR_NOTE,
        ),
        Pair(
            "high-quality",
            "High quality",
            asr_model="qwen3-asr-1.7b",
            polish_model="qwen3.8-27b-mlx",
            catalog_asr="qwen3-asr-1.7b",
            catalog_polish="qwen3.8-27b-instruct",
            asr=_QWEN3_ASR_1_7B,
            polish=PolishThresholds(
                min_check_pass_rate=0.95, max_short_latency_p95_s=6.0, max_long_latency_p95_s=30.0
            ),
            note=(
                f"{_QWEN3_ASR_NOTE} The app runs the unsloth UD-Q4_K_M GGUF of Qwen3.8-27B; the "
                "bench has only the MLX 4-bit conversion, so quality and latency are estimates."
            ),
        ),
    )
}

ALL_PAIRS = "all"


@dataclass(frozen=True, slots=True)
class MetricResult:
    name: str
    verdict: Verdict
    value: float | int | None
    limit: float | int | None
    comparison: str
    detail: str = ""

    def as_json(self) -> dict[str, Any]:
        return {
            "name": self.name,
            "verdict": self.verdict.value,
            "value": self.value,
            "limit": self.limit,
            "comparison": self.comparison,
            "detail": self.detail,
        }


@dataclass(frozen=True, slots=True)
class PairResult:
    pair: Pair
    metrics: tuple[MetricResult, ...]

    @property
    def verdict(self) -> Verdict:
        return combine(m.verdict for m in self.metrics)

    def as_json(self) -> dict[str, Any]:
        return {
            "pair": self.pair.key,
            "label": self.pair.label,
            "default": self.pair.default,
            "asr_model": self.pair.asr_model,
            "polish_model": self.pair.polish_model,
            "catalog_asr": self.pair.catalog_asr,
            "catalog_polish": self.pair.catalog_polish,
            "note": self.pair.note,
            "verdict": self.verdict.value,
            "metrics": [m.as_json() for m in self.metrics],
        }


@dataclass(frozen=True, slots=True)
class GateReport:
    chip: str
    store: str
    pairs: tuple[PairResult, ...] = field(default_factory=tuple)

    @property
    def verdict(self) -> Verdict:
        return combine(p.verdict for p in self.pairs)

    @property
    def exit_code(self) -> int:
        return 0 if self.verdict is Verdict.PASS else 1

    def as_json(self) -> dict[str, Any]:
        return {
            "chip": self.chip,
            "store": self.store,
            "verdict": self.verdict.value,
            "exit_code": self.exit_code,
            "pairs": [p.as_json() for p in self.pairs],
        }


def combine(verdicts: Iterable[Verdict]) -> Verdict:
    """FAIL beats MISSING beats PASS; nothing to judge is MISSING."""
    seen = set(verdicts)
    if not seen:
        return Verdict.MISSING
    if Verdict.FAIL in seen:
        return Verdict.FAIL
    if Verdict.MISSING in seen:
        return Verdict.MISSING
    return Verdict.PASS


def select_pairs(selection: str | Sequence[str] | None) -> list[Pair]:
    if selection is None or selection == ALL_PAIRS:
        return list(PAIRS.values())
    keys = [selection] if isinstance(selection, str) else list(selection)
    unknown = [key for key in keys if key not in PAIRS]
    if unknown:
        msg = (
            f"unknown pair {', '.join(map(repr, unknown))}; "
            f"available: {', '.join(PAIRS)} or {ALL_PAIRS}"
        )
        raise ValueError(msg)
    return [PAIRS[key] for key in keys]


def percentile(values: Sequence[float], fraction: float) -> float:
    """Nearest-rank percentile, so the value is always one that was measured."""
    ordered = sorted(values)
    return ordered[max(0, math.ceil(fraction * len(ordered)) - 1)]


def _ceiling(name: str, value: float | None, limit: float, detail: str = "") -> MetricResult:
    if value is None:
        return MetricResult(name, Verdict.MISSING, None, limit, "<=", detail or "no fresh records")
    verdict = Verdict.PASS if value <= limit else Verdict.FAIL
    return MetricResult(name, verdict, round(value, 4), limit, "<=", detail)


def _floor(name: str, value: float | None, limit: float, detail: str = "") -> MetricResult:
    if value is None:
        return MetricResult(name, Verdict.MISSING, None, limit, ">=", detail or "no fresh records")
    verdict = Verdict.PASS if value >= limit else Verdict.FAIL
    return MetricResult(name, verdict, round(value, 4), limit, ">=", detail)


def _zero(name: str, offenders: Sequence[str] | None) -> MetricResult:
    if offenders is None:
        return MetricResult(name, Verdict.MISSING, None, 0, "==", "no fresh records")
    verdict = Verdict.PASS if not offenders else Verdict.FAIL
    return MetricResult(name, verdict, len(offenders), 0, "==", _listing(offenders))


def _coverage(name: str, expected: int, fresh: int, stale: int, detail: str = "") -> MetricResult:
    parts = [f"{fresh} of {expected} cases have a fresh record"]
    if stale:
        parts.append(f"{stale} stale")
    if detail:
        parts.append(detail)
    verdict = Verdict.PASS if expected and fresh == expected else Verdict.MISSING
    return MetricResult(name, verdict, fresh, expected, "==", ", ".join(parts))


def _listing(items: Sequence[str], limit: int = 5) -> str:
    shown = ", ".join(items[:limit])
    return f"{shown} and {len(items) - limit} more" if len(items) > limit else shown


def _mean(values: Sequence[float]) -> float | None:
    return sum(values) / len(values) if values else None


@dataclass(frozen=True, slots=True)
class _AsrCase:
    case_id: str
    clip: Clip
    hotwords: bool


def evaluate_asr(
    model_key: str, thresholds: AsrThresholds, store: ResultStore, clips: Sequence[Clip]
) -> list[MetricResult]:
    spec = get_asr_spec(model_key)
    expected = [_AsrCase(clip.name, clip, False) for clip in clips]
    if thresholds.max_hotword_cer is not None:
        if not spec.supports_hotwords:
            msg = f"{model_key}: the pair requires hotwords, which the model does not support"
            raise ValueError(msg)
        expected += [_AsrCase(f"{c.name}+hotwords", c, True) for c in clips if c.hotwords]

    fresh: list[tuple[_AsrCase, dict[str, Any]]] = []
    stale = 0
    unchecked = 0
    for case in expected:
        record = store.records.get(case.case_id)
        if record is None:
            continue
        # Freshness is checked only when the clip audio exists, as in `asr report`.
        if case.clip.path.exists():
            current = asr_benchmark.build_cases(spec, [case.clip])
            fingerprints = {c.id: c.fingerprint for c in current}
            if record.fingerprint != fingerprints.get(case.case_id):
                stale += 1
                continue
        else:
            unchecked += 1
        fresh.append((case, record.result))

    if store.records:
        note = f"freshness unchecked for {unchecked} without synthesized audio" if unchecked else ""
        coverage = _coverage("asr.coverage", len(expected), len(fresh), stale, note)
    else:
        coverage = MetricResult(
            "asr.coverage",
            Verdict.MISSING,
            0,
            len(expected),
            "==",
            f"no results for {model_key} (run `dito-bench asr run -m {model_key}`)",
        )
    empty = [case.case_id for case, result in fresh if not result["text"].strip()]
    metrics = [coverage, _zero("asr.empty_outputs", empty if fresh else None)]
    plain = [(case, result) for case, result in fresh if not case.clip.hotwords]
    for lang, limit in thresholds.max_error.items():
        errors = [
            score(case.clip.text, result["text"], lang).value
            for case, result in plain
            if case.clip.lang == lang
        ]
        kind = "wer" if lang == "en" else "cer"
        metrics.append(_ceiling(f"asr.{kind}.{lang}", _mean(errors), limit))
    if thresholds.max_hotword_cer is not None:
        hotword_errors = [
            score(case.clip.text, result["text"], case.clip.lang).value
            for case, result in fresh
            if case.hotwords
        ]
        metrics.append(
            _ceiling("asr.hotwords.cer", _mean(hotword_errors), thresholds.max_hotword_cer)
        )
    latencies = [float(result["elapsed_s"]) for _, result in fresh]
    metrics.append(
        _ceiling(
            "asr.latency_max_s",
            max(latencies) if latencies else None,
            thresholds.max_latency_s,
        )
    )
    return metrics


def _check_failures(case: PolishCase, text: str) -> list[str]:
    quality = polish_benchmark.score_output(case, text)
    reasons = [f"missing {fact!r}" for fact in quality["missing"]]
    reasons += [f"kept {term!r}" for term in quality["forbidden"]]
    if case.unchanged and not quality["unchanged"]:
        reasons.append("changed a clean control")
    return reasons


def _has_checks(case: PolishCase) -> bool:
    return bool(case.required or case.forbidden or case.unchanged)


def evaluate_polish(
    model_key: str,
    thresholds: PolishThresholds,
    store: ResultStore,
    cases: Sequence[PolishCase],
) -> list[MetricResult]:
    gated = [case for case in cases if case.sampling == GATED_SAMPLING]
    fingerprints = {c.id: c.fingerprint for c in polish_benchmark.build_cases(gated)}
    fresh: list[tuple[PolishCase, dict[str, Any]]] = []
    stale = 0
    for case in gated:
        record = store.records.get(case.id)
        if record is None:
            continue
        if record.fingerprint != fingerprints[case.id]:
            stale += 1
            continue
        fresh.append((case, record.result))

    if store.records:
        coverage = _coverage("polish.coverage", len(gated), len(fresh), stale)
    else:
        coverage = MetricResult(
            "polish.coverage",
            Verdict.MISSING,
            0,
            len(gated),
            "==",
            f"no results for {model_key} (run `dito-bench polish run -m {model_key}`)",
        )

    def offenders(test: Callable[[PolishCase, dict[str, Any]], bool]) -> list[str] | None:
        if not fresh:
            return None
        return [case.id for case, result in fresh if test(case, result)]

    checked = [(case, result) for case, result in fresh if _has_checks(case)]
    failures = [
        f"{case.id} ({'; '.join(reasons)})"
        for case, result in checked
        if (reasons := _check_failures(case, result["text"]))
    ]
    passed = len(checked) - len(failures)
    pass_rate = passed / len(checked) if checked else None
    check_detail = f"{passed} of {len(checked)} passed" if checked else ""
    if failures:
        check_detail += f", failed: {_listing(failures, 3)}"
    short = [r["elapsed_s"] for c, r in fresh if len(c.text) <= SHORT_INPUT_MAX_CHARS]
    long = [r["elapsed_s"] for c, r in fresh if len(c.text) > SHORT_INPUT_MAX_CHARS]
    return [
        coverage,
        _zero("polish.empty_outputs", offenders(lambda _, r: not r["text"].strip())),
        _zero(
            "polish.scaffold_leaks",
            offenders(lambda _, r: any(marker in r["text"] for marker in SCAFFOLD_MARKERS)),
        ),
        _zero(
            "polish.truncated",
            offenders(
                lambda _, r: r.get("max_tokens") is not None and r["tokens"] >= r["max_tokens"]
            ),
        ),
        _floor(
            "polish.check_pass_rate",
            pass_rate,
            thresholds.min_check_pass_rate,
            check_detail,
        ),
        _ceiling(
            "polish.latency_short_p95_s",
            percentile(short, 0.95) if short else None,
            thresholds.max_short_latency_p95_s,
            f"{len(short)} inputs of at most {SHORT_INPUT_MAX_CHARS} characters" if short else "",
        ),
        _ceiling(
            "polish.latency_long_p95_s",
            percentile(long, 0.95) if long else None,
            thresholds.max_long_latency_p95_s,
            f"{len(long)} inputs over {SHORT_INPUT_MAX_CHARS} characters" if long else "",
        ),
    ]


def evaluate_pair(
    pair: Pair,
    *,
    chip_slug: str,
    root: Path,
    clips: Sequence[Clip],
    cases: Sequence[PolishCase],
) -> PairResult:
    asr_store = ResultStore.open(asr_benchmark.TASK, chip_slug, pair.asr_model, root)
    polish_store = ResultStore.open(polish_benchmark.TASK, chip_slug, pair.polish_model, root)
    metrics = evaluate_asr(pair.asr_model, pair.asr, asr_store, clips)
    metrics += evaluate_polish(pair.polish_model, pair.polish, polish_store, cases)
    return PairResult(pair, tuple(metrics))


def evaluate_gate(
    selection: str | Sequence[str] | None = ALL_PAIRS,
    *,
    chip_slug: str,
    root: Path = RESULTS_DIR,
    clips: Sequence[Clip] | None = None,
    cases: Sequence[PolishCase] | None = None,
) -> GateReport:
    """Judge the selected pairs from the stored results of one chip. Runs no model."""
    pairs = select_pairs(selection)
    clips = load_clips() if clips is None else clips
    cases = polish_benchmark.load_cases() if cases is None else cases
    results = tuple(
        evaluate_pair(pair, chip_slug=chip_slug, root=root, clips=clips, cases=cases)
        for pair in pairs
    )
    return GateReport(chip_slug, str(root), results)


def render(report: GateReport) -> str:
    lines = [f"Quality gate for {report.chip} (store: {report.store})", ""]
    for result in report.pairs:
        pair = result.pair
        default = ", default" if pair.default else ""
        lines.append(
            f"{result.verdict.value:<7} {pair.key} ({pair.label}{default}): "
            f"ASR {pair.asr_model}, polish {pair.polish_model}"
        )
        for metric in result.metrics:
            value = "none" if metric.value is None else metric.value
            line = (
                f"  {metric.verdict.value:<7} {metric.name}: {value} "
                f"(limit {metric.comparison} {metric.limit})"
            )
            if metric.detail:
                line += f", {metric.detail}"
            lines.append(line)
        if pair.note:
            lines.append(f"  Note: {pair.note}")
        lines.append("")
    lines.append(f"Gate: {report.verdict.value} (exit code {report.exit_code})")
    return "\n".join(lines)
