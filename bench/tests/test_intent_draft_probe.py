import json
import re
from collections import Counter
from pathlib import Path

import pytest

from dito_bench.intent.data import LANGS, NEAR_TEST, _bigrams, load_cases, load_train, normalize
from dito_bench.intent.experiments.draft import (
    CATEGORIES,
    DRAFT_PROBE_PATH,
    FIELDS,
    absorption_markdown,
    load_draft_probe,
)

FORBIDDEN_SEPARATORS = ("\u00b7", "|", "\uff5c", "\u30fb")
LEAK_PATTERNS = (
    re.compile(r"https?://"),
    re.compile(r"\S+@\S+\.\w+"),
    re.compile(r"\b[\w-]+\.(?:com|net|org|io|dev|local|internal|corp|lan|jp|cn)\b", re.IGNORECASE),
    re.compile(r"\b(?:\d{1,3}\.){3}\d{1,3}\b"),
)


@pytest.fixture(scope="module")
def cases() -> list:
    return load_draft_probe()


def test_every_case_has_exactly_the_schema_fields() -> None:
    raw = json.loads(DRAFT_PROBE_PATH.read_text(encoding="utf-8"))
    assert all(tuple(r) == FIELDS for r in raw)


def test_ids_run_in_order_per_language(cases: list) -> None:
    for lang in LANGS:
        ids = [c.id for c in cases if c.lang == lang]
        assert ids == [f"{lang}-dp{n:03d}" for n in range(1, len(ids) + 1)]


def test_languages_are_balanced(cases: list) -> None:
    per_lang = Counter(c.lang for c in cases)
    assert set(per_lang) == set(LANGS)
    assert len(set(per_lang.values())) == 1
    assert 30 <= per_lang["en"] <= 40


def test_every_boundary_has_both_sides_in_every_language(cases: list) -> None:
    sides = Counter((c.lang, c.category, c.is_draft) for c in cases)
    for lang in LANGS:
        assert sides[lang, "draft", True] >= 10
        assert sides[lang, "draft", False] == 0
        for category in CATEGORIES[1:]:
            assert sides[lang, category, True] >= 3
            assert sides[lang, category, False] == sides[lang, category, True]


def test_labels_follow_the_candidate_rules(cases: list) -> None:
    for c in cases:
        assert c.text
        assert c.text.strip() == c.text
        if c.is_draft:
            assert c.expected_current == "none"
        else:
            assert c.expected_with_draft == c.expected_current == c.category


def test_none_side_has_a_negated_request_per_language(cases: list) -> None:
    none_side = [c for c in cases if c.category == "none" and not c.is_draft]
    assert all(any("negation" in c.tags for c in none_side if c.lang == lang) for lang in LANGS)


def test_no_text_repeats_inside_the_probe(cases: list) -> None:
    keys = [normalize(c.text) for c in cases]
    assert len(set(keys)) == len(keys)


def test_no_text_is_a_test_or_training_case_in_other_words(cases: list) -> None:
    test = load_cases()
    train, _ = load_train(test)
    existing = test + train
    keys = {normalize(c.text) for c in existing}
    assert not [c.id for c in cases if normalize(c.text) in keys]
    by_lang = {lang: [_bigrams(e.text) for e in existing if e.lang == lang] for lang in LANGS}
    near = []
    for c in cases:
        mine = _bigrams(c.text)
        if any(len(mine & theirs) / len(mine | theirs) >= NEAR_TEST for theirs in by_lang[c.lang]):
            near.append(c.id)
    assert not near


def test_probe_is_outside_the_training_split() -> None:
    from dito_bench.intent.data import TRAIN_DIR

    assert DRAFT_PROBE_PATH.parent != TRAIN_DIR
    assert {c.id for c in load_train()[0]}.isdisjoint(c.id for c in load_draft_probe())


def test_no_separators_or_leaked_identifiers(cases: list) -> None:
    for c in cases:
        for value in (c.text, c.note, c.pair):
            assert not any(sep in value for sep in FORBIDDEN_SEPARATORS), c.id
            assert not any(p.search(value) for p in LEAK_PATTERNS), c.id


def test_asr_errors_carry_a_note(cases: list) -> None:
    assert all(" -> " in c.note for c in cases if "asr_error" in c.tags)


def _write(tmp_path: Path, rows: list[dict]) -> Path:
    path = tmp_path / "probe.json"
    path.write_text(json.dumps(rows, ensure_ascii=False), encoding="utf-8")
    return path


def _row(n: int, category: str, with_draft: str, pair: str = "") -> dict:
    return {
        "id": f"en-dp{n:03d}",
        "lang": "en",
        "text": f"case number {n}",
        "category": category,
        "pair": pair,
        "expected_with_draft": with_draft,
        "expected_current": "none" if with_draft == "draft" else with_draft,
        "complexity": "simple",
        "tags": [],
        "note": "",
    }


@pytest.mark.parametrize(
    ("change", "message"),
    [
        ({"expected_current": "reply"}, "the guide gives 'none'"),
        ({"expected_with_draft": "polish"}, "off its boundary"),
        ({"category": "summarize"}, "category"),
        ({"pair": "en-x"}, "needs a pair"),
        ({"text": "  "}, "empty text"),
        ({"tags": ["asr_error"]}, "asr_error without a note"),
    ],
)
def test_loader_rejects_a_bad_case(tmp_path: Path, change: dict, message: str) -> None:
    row = _row(1, "draft", "draft") | change
    with pytest.raises(ValueError, match=message):
        load_draft_probe(_write(tmp_path, [row]))


def test_loader_rejects_a_pair_with_two_draft_sides(tmp_path: Path) -> None:
    rows = [_row(1, "reply", "draft", "p"), _row(2, "reply", "draft", "p")]
    with pytest.raises(ValueError, match="pair p"):
        load_draft_probe(_write(tmp_path, rows))


def test_absorption_counts_where_each_side_went(tmp_path: Path) -> None:
    rows = [
        _row(1, "draft", "draft"),
        _row(2, "reply", "draft", "p"),
        _row(3, "reply", "reply", "p"),
        _row(4, "draft", "draft"),
    ]
    cases = load_draft_probe(_write(tmp_path, rows))
    decisions = [
        {"intent": "reply", "confidence": 0.95},
        {"intent": "reply", "confidence": 0.5},
        {"intent": "reply", "confidence": 0.99},
        {"intent": "none", "confidence": 0.97},
    ]
    text = absorption_markdown(cases, decisions, "qwen3.5-4b")
    assert text.startswith("## qwen3.5-4b")
    assert "| en | 3 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 1 | 1 | 1 |" in text
    assert "| `draft` and `reply` | 1 of 1 | 1 of 1 |" in text
    with pytest.raises(ValueError, match="2 decisions for 4 cases"):
        absorption_markdown(cases, decisions[:2])
