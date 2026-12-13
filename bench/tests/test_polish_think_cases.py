import json
import re
from collections import Counter
from typing import Any

import pytest

from dito_bench.paths import DATA_DIR
from dito_bench.polish.base import SAMPLING_PROFILES
from dito_bench.polish.benchmark import PolishCase, _contains, load_cases, passes, score_output
from dito_bench.polish.prompts import TARGETS

GROUP = "think-dictation"
LANGS = ("ja", "zh", "en")
KINDS_PER_LANG = {"self-correction": 3, "side-note": 2, "restructure": 2, "list-boundary": 3}
ID_KIND = {
    "correction": "self-correction",
    "aside": "side-note",
    "reorder": "restructure",
    "list": "list-boundary",
    "prose": "list-boundary",
}
ID_PATTERN = re.compile(r"t-(ja|zh|en)-(correction|aside|reorder|list|prose)-\d{2}")
FIELDS = {
    "id",
    "lang",
    "note",
    "group",
    "kind",
    "text",
    "required",
    "forbidden",
    "features",
    "targets",
    "samplings",
    "reference",
}
FEATURES = {"list_items", "ordered", "once"}
SEPARATORS = ("\u00b7", "|", "\uff5c", "\u30fb")
IDENTIFIER = re.compile(r"https?://|www\.|\S+@\S+|\.(?:com|net|org|io|internal|local)\b", re.I)
AGENT_TARGETS = {"herdr", "orca", "rex"}


def _raw() -> list[dict[str, Any]]:
    return json.loads((DATA_DIR / "polish_cases.json").read_text(encoding="utf-8"))


def _think() -> list[dict[str, Any]]:
    return [item for item in _raw() if item.get("group") == GROUP]


def _variants(item: dict[str, Any]) -> list[PolishCase]:
    return [case for case in load_cases(GROUP) if case.source_id == item["id"]]


THINK = _think()


def test_ids_are_unique_across_every_case() -> None:
    counts = Counter(item["id"] for item in _raw())
    assert [case_id for case_id, count in counts.items() if count > 1] == []


def test_cases_are_balanced_across_languages_and_kinds() -> None:
    assert len(THINK) == 30
    assert Counter(item["lang"] for item in THINK) == dict.fromkeys(LANGS, 10)
    for lang in LANGS:
        kinds = Counter(item["kind"] for item in THINK if item["lang"] == lang)
        assert kinds == KINDS_PER_LANG, lang


@pytest.mark.parametrize("item", THINK, ids=lambda item: item["id"])
def test_case_follows_the_schema(item: dict[str, Any]) -> None:
    match = ID_PATTERN.fullmatch(item["id"])
    assert match, item["id"]
    assert match.group(1) == item["lang"]
    assert ID_KIND[match.group(2)] == item["kind"]
    assert set(item) <= FIELDS
    assert {"id", "lang", "note", "text", "targets", "samplings", "reference"} <= set(item)
    assert item["required"], "every case names the facts that must survive"
    assert set(item["targets"]) <= set(TARGETS)
    assert set(item["samplings"]) <= set(SAMPLING_PROFILES)
    assert len(set(item["targets"])) == len(item["targets"])
    assert all(isinstance(term, str) and term.strip() for term in item["required"])
    assert all(isinstance(term, str) and term.strip() for term in item.get("forbidden", ()))
    features = item.get("features", {})
    assert set(features) <= FEATURES
    assert isinstance(features.get("list_items", 0), int)
    assert len(_variants(item)) == len(item["targets"]) * len(item["samplings"])


@pytest.mark.parametrize("item", THINK, ids=lambda item: item["id"])
def test_checks_come_from_the_transcript_and_do_not_contradict(item: dict[str, Any]) -> None:
    required = item["required"]
    forbidden = item.get("forbidden", [])
    for term in [*required, *forbidden, *item.get("features", {}).get("once", [])]:
        assert _contains(item["text"], term), term
    for fact in required:
        assert not [term for term in forbidden if _contains(fact, term)], fact
    for term in forbidden:
        assert not [fact for fact in required if _contains(term, fact)], term


@pytest.mark.parametrize("item", THINK, ids=lambda item: item["id"])
def test_reference_passes_every_check(item: dict[str, Any]) -> None:
    for case in _variants(item):
        quality = score_output(case, item["reference"])
        assert passes(case, quality), (case.id, quality)


@pytest.mark.parametrize(
    "item", [item for item in THINK if "-prose-" not in item["id"]], ids=lambda item: item["id"]
)
def test_raw_transcript_fails_its_checks(item: dict[str, Any]) -> None:
    for case in _variants(item):
        assert not passes(case, score_output(case, case.text)), case.id


def test_list_boundary_pairs_lists_with_prose_controls() -> None:
    for lang in LANGS:
        boundary = [i for i in THINK if i["lang"] == lang and i["kind"] == "list-boundary"]
        expected = sorted(item["features"]["list_items"] for item in boundary)
        assert expected[0] == 0
        assert expected[-1] >= 2
    for item in THINK:
        features = item.get("features", {})
        if features.get("ordered"):
            assert set(item["targets"]) <= AGENT_TARGETS, item["id"]
        if item["kind"] in ("self-correction", "side-note"):
            assert features.get("list_items") == 0, item["id"]


@pytest.mark.parametrize("item", THINK, ids=lambda item: item["id"])
def test_text_has_no_separators_or_identifiers(item: dict[str, Any]) -> None:
    fields = [item["text"], item["note"], item["reference"], *item["required"]]
    fields += item.get("forbidden", [])
    for value in fields:
        assert not [mark for mark in SEPARATORS if mark in value], value
        assert not IDENTIFIER.search(value), value
    assert item["note"].isascii()


def test_group_filter_keeps_only_that_group() -> None:
    cases = load_cases(GROUP)
    assert {case.group for case in cases} == {GROUP}
    assert len(cases) == sum(len(i["targets"]) * len(i["samplings"]) for i in THINK)
    assert len(load_cases()) > len(cases)
    with pytest.raises(
        ValueError, match=r"unknown polish group 'think'; available: .*think-dictation"
    ):
        load_cases("think")


def _synthetic(**features: Any) -> PolishCase:
    return PolishCase(
        id="synthetic", source_id="synthetic", lang="en", note="", text="", features=features
    )


def test_structure_check_counts_list_lines() -> None:
    ordered = _synthetic(list_items=2, ordered=True)
    assert score_output(ordered, "1. Pull main.\n2. Run tests.\nDo not fix yet.")["structure_ok"]
    assert not score_output(ordered, "• Pull main.\n• Run tests.")["structure_ok"]
    assert not score_output(ordered, "Pull main, then run tests.")["structure_ok"]
    prose = _synthetic(list_items=0)
    assert score_output(prose, "Sounds good, I will reply tomorrow.")["structure_ok"]
    assert not score_output(prose, "- Sounds good.\n- I will reply tomorrow.")["structure_ok"]
    assert score_output(_synthetic(), "- a\n- b")["structure_ok"] is None


def test_once_check_reports_repeated_facts() -> None:
    case = _synthetic(once=["at 4"])
    assert score_output(case, "The meeting is at 4 in room 6B.")["repeated"] == []
    assert score_output(case, "It is at 4. Yes, at 4.")["repeated"] == ["at 4"]


def test_clock_suffixes_match_with_or_without_periods() -> None:
    assert _contains("Thursday at 3 PM works.", "3 p.m.")
    assert _contains("Start at 9 a.m. sharp.", "9 a.m.")
    assert not _contains("Thursday at 3 PM works.", "10 a.m.")
