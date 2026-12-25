#!/usr/bin/env python3
"""Check that design/dito.figcraft holds no saved snapshot, no unused image and no text in a stray language.

Reads the file as a zip and needs no FigCraft tooling. `--clean` removes the snapshots and unused images instead.
What the language check can and cannot see is described in design/README.md, "File check".
"""

import argparse
import json
import os
import re
import shutil
import sys
import tomllib
import unicodedata
import zipfile
import zlib
from collections import defaultdict
from contextlib import contextmanager
from pathlib import Path

from figcraft_nodes import flatten_nodes

ROOT = Path(__file__).resolve().parent.parent
DOCUMENT = "document.json"
IMAGES = "images/"
SNAPSHOTS = "versions/"
SNAPSHOT_INDEX = "versions/index.json"
IMAGE_INDEX_KEY = re.compile(r'"imageIndex":\s*')
# cp932 adds the name variants JIS X 0213 leaves out, such as U+9AD9 in the surname Takahashi.
JAPANESE_ENCODINGS = ("euc_jis_2004", "cp932")
# In no Japanese encoding, but the first character of the names Yoshinoya and Yoshida in their common variant.
JAPANESE_NAME_FORMS = {"\U00020bb7"}
# The encodings also hold old forms and rare characters. These are the common Chinese ones modern Japanese does not
# write. Forms that live on in Japanese names stay out, because the check may only flag what is certain.
CHINESE_ONLY = set(
    "體發聲數點變擔擇擴據斷繼續屬譯寫證經輕徑稱處號區圖圍參廢隨遲遞醫歐穩辭齒齡殘潛畫觸效腦戀繪黨亂沒"
    "你們嗎麼它檔匯佔刪辦"
    "开复无从确启帮"
)


class DesignFileError(Exception):
    """The file cannot be checked or cleaned; the message is the whole explanation for the user."""


def is_foreign(char):
    name = unicodedata.name(char, "")
    if "HANGUL" in name or "CYRILLIC" in name:
        return True
    if not name.startswith(("CJK UNIFIED IDEOGRAPH", "CJK COMPATIBILITY IDEOGRAPH")):
        return False
    if char in JAPANESE_NAME_FORMS:
        return False
    return char in CHINESE_ONLY or not any(encodes(char, codec) for codec in JAPANESE_ENCODINGS)


def encodes(char, codec):
    try:
        char.encode(codec)
    except UnicodeEncodeError:
        return False
    return True


def strings(value):
    if isinstance(value, str):
        yield value
    elif isinstance(value, dict):
        for item in value.values():
            yield from strings(item)
    elif isinstance(value, list):
        for item in value:
            yield from strings(item)


def texts(node):
    yield "name", node.get("name") or ""
    yield "text", node.get("characters") or ""
    for prop, value in (node.get("props") or {}).items():
        for text in strings(value):
            yield f"property `{prop}`", text
    for annotation in node.get("annotations") or []:
        yield "annotation", annotation.get("label") or ""


def localization_page():
    """The one page any language may appear on, by its id in design/sections.toml so renumbering cannot break it."""
    page = tomllib.loads((ROOT / "design/sections.toml").read_text(encoding="utf-8"))["localization"]
    return f"{page['board']} {page['layer']}"


def load_exceptions(path):
    entries = tomllib.loads(path.read_text(encoding="utf-8")).get("exception", [])
    return {(entry["layer"], entry["text"]) for entry in entries}


def shorten(text, limit=60):
    line = " ".join(text.split())
    return line if len(line) <= limit else f"{line[:limit]}..."


def language_errors(document, exceptions):
    raw = document["nodes"]
    allowed_page = localization_page()
    if not any(raw[str(page)]["name"] == allowed_page for page in document["pages"]):
        error = f"page `{allowed_page}` is not in the file. Fix: update `[localization]` in design/sections.toml"
        return [error], set()

    nodes = flatten_nodes(document)
    foreign = {char for char in set("".join(t for n in nodes.values() for _, t in texts(n))) if is_foreign(char)}
    found = defaultdict(list)
    used = set()
    for key, node in nodes.items():
        hits = [(kind, text) for kind, text in texts(node) if not foreign.isdisjoint(text)]
        if not hits:
            continue
        path = [node]
        while path[-1].get("parent") is not None:
            path.append(nodes[path[-1]["parent"]])
        page = path[-1]["name"]
        layer = node.get("name", "")
        if page == allowed_page:
            continue
        board = path[-2]["name"] if len(path) > 1 else page
        for kind, text in hits:
            if (layer, text) in exceptions:
                used.add((layer, text))
            else:
                found[page, board, layer, kind, text].append(key)

    errors = []
    for (page, board, layer, kind, text), ids in found.items():
        chars = "".join(dict.fromkeys(char for char in text if char in foreign))
        layers = f"id {ids[0]}" if len(ids) == 1 else f"{len(ids)} layers, first id {ids[0]}"
        errors.append(
            f"page `{page}`, board `{board}`, layer `{shorten(layer)}` ({layers}): the {kind} `{shorten(text)}` "
            f"has characters Japanese does not use: {shorten(chars, 20)}. Fix: write notes and layer names in English "
            f"and screen text in Japanese, or move the layer to page `{allowed_page}`. If the app's Japanese screen "
            f"really shows this text, add it to design/language-exceptions.toml"
        )
    return errors, exceptions - used


def snapshot_names(archive):
    names = archive.namelist()
    if SNAPSHOT_INDEX in names:
        versions = json.loads(archive.read(SNAPSHOT_INDEX)).get("versions", [])
        if versions:
            return [version.get("name") or version["id"] for version in versions]
    return [name for name in names if name.startswith(SNAPSHOTS)]


def split_image_index(text):
    """The document text before and after its image index, and the index itself."""
    key = IMAGE_INDEX_KEY.search(text)
    if key is None:
        raise ValueError("the document has no image index")
    start = key.end()
    index, end = json.JSONDecoder().raw_decode(text, start)
    return text[:start], index, text[end:]


def unused_images(archive, text):
    """Images nothing else in the document mentions, whether the file holds their data, their index entry or both."""
    before, index, after = split_image_index(text)
    sizes = {image["hash"]: f"{image['width']} x {image['height']} px" for image in index}
    for name in archive.namelist():
        if name.startswith(IMAGES):
            sizes.setdefault(name.removeprefix(IMAGES), "size unknown")
    return {image: size for image, size in sizes.items() if image not in before and image not in after}


@contextmanager
def opened(path):
    """The archive and its document text, with one plain error for a missing or damaged file."""
    if not path.is_file():
        raise DesignFileError(f"{path} does not exist. Fix: check the path, or restore the file from git")
    try:
        with zipfile.ZipFile(path) as archive:
            yield archive, archive.read(DOCUMENT).decode()
    except (zipfile.BadZipFile, zlib.error, EOFError, KeyError, ValueError) as error:
        raise DesignFileError(
            f"{path} is damaged or not a FigCraft file ({error}). Fix: save it again from FigCraft, "
            f"or restore it from git"
        ) from error


def check(path, exceptions):
    with opened(path) as (archive, text):
        document = json.loads(text)
        snapshots = snapshot_names(archive)
        images = unused_images(archive, text)
    fix = "Fix: save and close the file in FigCraft, then run `mise run clean:design`"
    errors = []
    if snapshots:
        errors.append(f"the file holds {len(snapshots)} saved snapshot(s): {', '.join(snapshots)}. {fix}")
    errors += [f"no layer on any page uses the image {image} ({size}). {fix}" for image, size in images.items()]
    language, stale = language_errors(document, exceptions)
    return errors + language, stale


def without_images(text, images):
    """Cut entries out of the image index and leave every other character of the document as FigCraft wrote it."""
    before, index, after = split_image_index(text)
    kept = [image for image in index if image["hash"] not in images]
    return before + json.dumps(kept, separators=(",", ":")) + after


def modification(path):
    """What a save by another app changes, or None when the file is gone."""
    try:
        status = path.stat()
    except FileNotFoundError:
        return None
    return status.st_mtime_ns, status.st_size


def clean(path):
    before = modification(path)
    with opened(path) as (source, text):
        images = unused_images(source, text)
        dropped = [
            name for name in source.namelist() if name.startswith(SNAPSHOTS) or name.removeprefix(IMAGES) in images
        ]
        if not dropped and not images:
            print("nothing to clean")
            return
        target = path.with_name(f"{path.name}.tmp")
        try:
            with zipfile.ZipFile(target, "w") as result:
                for entry in source.infolist():
                    if entry.filename in dropped:
                        continue
                    data = source.read(entry)
                    if entry.filename == DOCUMENT and images:
                        data = without_images(text, images).encode()
                    result.writestr(entry, data)
            shutil.copymode(path, target)
            if modification(path) != before:
                raise DesignFileError(
                    f"{path} changed while it was being cleaned, so nothing was replaced. "
                    "Fix: close it in FigCraft and run `mise run clean:design` again"
                )
            os.replace(target, path)
        finally:
            target.unlink(missing_ok=True)
    for name in dropped:
        print(f"removed {name}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("file", nargs="?", type=Path, default=ROOT / "design/dito.figcraft")
    parser.add_argument("--exceptions", type=Path, default=ROOT / "design/language-exceptions.toml")
    parser.add_argument("--clean", action="store_true", help="remove the snapshots and unused images from the file")
    args = parser.parse_args()
    try:
        if args.clean:
            clean(args.file)
            return 0
        errors, stale = check(args.file, load_exceptions(args.exceptions))
    except DesignFileError as error:
        print(f"error: {error}")
        return 1
    for layer, text in sorted(stale):
        print(f"note: {args.exceptions.name}: no layer `{layer}` needs the exception `{shorten(text)}` any more")
    for error in errors:
        print(f"error: {error}")
    print(f"{args.file.name}: {len(errors)} errors")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
