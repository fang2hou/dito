"""The `draft` probe: how the eight-intent router reads requests to write new text.

`data/intent/draft_probe.json` holds spoken requests for a candidate ninth intent, `draft` (write
an email, a message, a note or a post from what the user says), and their contrast cases on each
boundary it would share with `reply`, `ask`, `rewrite` and `none`. Its labeling rules are the
candidate section of `data/intent/GUIDE.md`. The set fits nothing and is not part of the train or
test split: it only shows where the shipped heads put these requests today.
"""

import json
from collections import Counter
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from ..data import COMPLEXITIES, INTENT_DATA_DIR, INTENTS, LANGS, TAGS
from ..models import resolve_gguf
from ..probe.runner import build_example
from ..report.tables import md
from ..stats import AUTO
from ..train.parity import DECIDE_EXAMPLE, run_decide

DRAFT_PROBE_PATH = INTENT_DATA_DIR / "draft_probe.json"
CANDIDATE_INTENTS = (*INTENTS, "draft")
# The intent a case's boundary sets `draft` against; `draft` alone marks the clear requests.
CATEGORIES = ("draft", "reply", "ask", "rewrite", "none")
# Intents whose confident decision runs no tool, so a draft request read as one misfires nothing.
NO_TOOL = ("cancel", "none")
FIELDS = (
    "id",
    "lang",
    "text",
    "category",
    "pair",
    "expected_with_draft",
    "expected_current",
    "complexity",
    "tags",
    "note",
)


@dataclass(frozen=True, slots=True)
class DraftCase:
    id: str
    lang: str
    text: str
    category: str
    # Shared by the two sides of one contrast pair; empty for the clear requests.
    pair: str
    expected_with_draft: str
    # The label under the shipped eight-intent guide: a draft request has no tool, so `none`.
    expected_current: str
    complexity: str
    tags: tuple[str, ...]
    note: str

    @property
    def is_draft(self) -> bool:
        return self.expected_with_draft == "draft"


def _parse(raw: Mapping[str, Any]) -> DraftCase:
    problems = [f"missing {name}" for name in FIELDS if name not in raw]
    if problems:
        msg = f"{raw.get('id', '?')}: {', '.join(problems)}"
        raise ValueError(msg)
    case = DraftCase(
        **{name: raw[name] for name in FIELDS if name != "tags"}, tags=tuple(raw["tags"])
    )
    checks = (
        ("lang", case.lang, LANGS),
        ("category", case.category, CATEGORIES),
        ("expected_with_draft", case.expected_with_draft, CANDIDATE_INTENTS),
        ("expected_current", case.expected_current, INTENTS),
        ("complexity", case.complexity, COMPLEXITIES),
    )
    problems = [f"{name} {value!r}" for name, value, allowed in checks if value not in allowed]
    problems += [f"tag {tag!r}" for tag in case.tags if tag not in TAGS]
    if not case.text.strip():
        problems.append("empty text")
    if case.expected_with_draft not in ("draft", case.category):
        problems.append(f"expected_with_draft {case.expected_with_draft!r} off its boundary")
    current = "none" if case.is_draft else case.expected_with_draft
    if case.expected_current != current:
        problems.append(f"expected_current {case.expected_current!r}, the guide gives {current!r}")
    if (case.category == "draft") != (case.pair == ""):
        problems.append("a contrast case needs a pair, a clear request has none")
    if "asr_error" in case.tags and not case.note:
        problems.append("asr_error without a note")
    if problems:
        msg = f"{case.id}: invalid {', '.join(problems)}"
        raise ValueError(msg)
    return case


def load_draft_probe(path: Path = DRAFT_PROBE_PATH) -> list[DraftCase]:
    """The probe cases, checked field by field; every pair has one `draft` side and one other."""
    cases = [_parse(raw) for raw in json.loads(path.read_text(encoding="utf-8"))]
    ids = [c.id for c in cases]
    if len(set(ids)) != len(ids):
        msg = f"{path}: duplicate case ids"
        raise ValueError(msg)
    sides: dict[str, list[DraftCase]] = {}
    for case in cases:
        if case.pair:
            sides.setdefault(case.pair, []).append(case)
    for pair, members in sides.items():
        shape = sorted((c.lang, c.category, c.is_draft) for c in members)
        if len(members) != 2 or shape[0][:2] != shape[1][:2] or shape[0][2] == shape[1][2]:
            msg = f"{path}: pair {pair} is not one draft and one contrast case of one language"
            raise ValueError(msg)
    return cases


def absorption_markdown(
    cases: Sequence[DraftCase], decisions: Sequence[Mapping[str, Any]], title: str = ""
) -> str:
    """Where the router put each case: the `draft` requests by the intent they were read as, and
    the contrast cases against their shipped label. `decisions` follow `cases` and carry the
    router's `intent` and `confidence`."""
    if len(cases) != len(decisions):
        msg = f"{len(decisions)} decisions for {len(cases)} cases"
        raise ValueError(msg)
    paired = list(zip(cases, decisions, strict=True))
    drafts = [(c, d) for c, d in paired if c.is_draft]
    rows = []
    for lang in (*LANGS, "all"):
        mine = [(c, d) for c, d in drafts if lang in ("all", c.lang)]
        read = Counter(d["intent"] for _, d in mine)
        confident = [d["intent"] for _, d in mine if d["confidence"] >= AUTO]
        no_tool = sum(intent in NO_TOOL for intent in confident)
        rows.append(
            [lang, len(mine), *(read[i] for i in INTENTS), len(confident) - no_tool, no_tool]
        )
    lines = [f"## {title}", ""] if title else []
    lines += [
        f"`draft` requests by the intent the router read ({len(drafts)} cases). At a confidence "
        f"of at least {AUTO} the app acts without asking: `auto tool` runs a tool on the wrong "
        "request, `auto none or cancel` runs nothing:",
        "",
        md(["lang", "cases", *INTENTS, "auto tool", "auto none or cancel"], rows),
        "",
        "By boundary: the contrast side against its shipped label, and the `draft` side read as "
        "that neighbour:",
        "",
    ]
    rows = []
    for category in CATEGORIES[1:]:
        side = [(c, d) for c, d in paired if c.category == category and not c.is_draft]
        mine = [(c, d) for c, d in paired if c.category == category and c.is_draft]
        right = sum(d["intent"] == c.expected_current for c, d in side)
        absorbed = sum(d["intent"] == category for _, d in mine)
        rows.append(
            [f"`draft` and `{category}`", f"{right} of {len(side)}", f"{absorbed} of {len(mine)}"]
        )
    lines.append(md(["boundary", "contrast side right", "`draft` side read as it"], rows))
    return "\n".join(lines)


def draft_markdown(
    keys: Sequence[str], path: Path = DRAFT_PROBE_PATH, log: Callable[[str], None] = print
) -> str:
    """Decide every probe case through the app path with each model, and report where it went."""
    cases = load_draft_probe(path)
    for key in keys:
        resolve_gguf(key)
    binary = build_example(DECIDE_EXAMPLE)
    parts = []
    for key in keys:
        log(f"{key}: deciding {len(cases)} draft probe cases")
        decisions = run_decide(binary, key, [(c.id, c.text) for c in cases])
        if [d["id"] for d in decisions] != [c.id for c in cases]:
            msg = f"{key}: intent_decide returned the cases in another order"
            raise ValueError(msg)
        parts.append(absorption_markdown(cases, decisions, key))
    return "\n\n".join(parts)
