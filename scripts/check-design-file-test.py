#!/usr/bin/env python3
"""Exercise scripts/check-design-file.py against small made-up design files."""

import importlib.util
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
import zipfile
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts/check-design-file.py"
EXCEPTIONS = ROOT / "design/language-exceptions.toml"
LOCALIZATION = tomllib.loads((ROOT / "design/sections.toml").read_text(encoding="utf-8"))["localization"]
LOCALIZATION_PAGE = f"{LOCALIZATION['board']} {LOCALIZATION['layer']}"
USED = "a" * 64
UNUSED = "b" * 64


def text_layer(text, name="label"):
    return {"name": name, "kind": {"type": "text", "characters": text}}


def japanese_messages(table):
    for value in table.values():
        if isinstance(value, dict):
            yield from japanese_messages(value)
        elif isinstance(value, str) and value == table.get("ja"):
            yield value


class DesignFileTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.file = Path(directory.name) / "made-up.figcraft"

    def write(self, layers=(), localized=(), images=(USED,), snapshots=(), localization=LOCALIZATION_PAGE):
        """A design with one screen page and the localization page, whose layers sit on one board each."""
        nodes = {}
        pages = {1: ("20 Settings", 2, layers), 3: (localization, 4, localized)}
        for page, (name, board, content) in pages.items():
            nodes[page] = {"id": page, "name": name, "kind": {"type": "page"}}
            nodes[board] = {"id": board, "name": "Board", "parent": page, "kind": {"type": "frame"}}
            for offset, layer in enumerate(content):
                key = page * 10000 + offset
                nodes[key] = {"id": key, "parent": board, **layer}
        nodes[2]["fills"] = [{"type": "image", "image": USED}]
        document = {
            "imageIndex": [{"hash": image, "width": 8, "height": 8} for image in images],
            "pages": list(pages),
            "nodes": nodes,
        }
        with zipfile.ZipFile(self.file, "w") as archive:
            archive.writestr("document.json", json.dumps(document, ensure_ascii=False))
            for image in images:
                archive.writestr(f"images/{image}", image)
            for snapshot in snapshots:
                archive.writestr(f"versions/{snapshot}.json", "{}")
            if snapshots:
                index = {"versions": [{"id": snapshot, "name": "Autosave"} for snapshot in snapshots]}
                archive.writestr("versions/index.json", json.dumps(index))

    def run_script(self, *args):
        return subprocess.run(
            [sys.executable, SCRIPT, *args, self.file], check=False, capture_output=True, text=True, encoding="utf-8"
        )

    def assert_passes(self):
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def assert_fails(self, *expected):
        result = self.run_script()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        for part in expected:
            self.assertIn(part, result.stdout)

    def test_snapshot_fails(self):
        self.write(snapshots=["1a2b"])
        self.assert_fails("1 saved snapshot(s): Autosave", "mise run clean:design")

    def test_unused_image_fails(self):
        self.write(images=[USED, UNUSED])
        self.assert_fails(f"no layer on any page uses the image {UNUSED} (8 x 8 px)", "1 errors")

    def test_clean_removes_only_snapshots_and_unused_images(self):
        self.write([text_layer("設定")], images=[USED, UNUSED], snapshots=["1a2b", "3c4d"])
        with zipfile.ZipFile(self.file) as archive:
            before = {name: archive.read(name) for name in archive.namelist()}
        self.assertEqual(self.run_script("--clean").returncode, 0)
        with zipfile.ZipFile(self.file) as archive:
            after = {name: archive.read(name) for name in archive.namelist()}
        self.assertEqual(set(after), {"document.json", f"images/{USED}"})
        old, new = json.loads(before["document.json"]), json.loads(after["document.json"])
        self.assertEqual([image["hash"] for image in new.pop("imageIndex")], [USED])
        old.pop("imageIndex")
        self.assertEqual(new, old)
        self.assert_passes()

    def test_clean_leaves_the_document_untouched_when_only_snapshots_go(self):
        self.write([text_layer("設定")], snapshots=["1a2b"])
        with zipfile.ZipFile(self.file) as archive:
            before = archive.read("document.json")
        self.run_script("--clean")
        with zipfile.ZipFile(self.file) as archive:
            self.assertEqual(archive.read("document.json"), before)

    def test_clean_replaces_the_file_in_one_step(self):
        self.write([text_layer("設定")], images=[USED, UNUSED], snapshots=["1a2b"])
        before = self.file.read_bytes()
        with self.file.open("rb") as original:
            self.assertEqual(self.run_script("--clean").returncode, 0)
            self.assertEqual(original.read(), before)
        self.assertNotEqual(self.file.read_bytes(), before)
        self.assertEqual(list(self.file.parent.iterdir()), [self.file])

    def test_clean_keeps_a_file_that_changed_meanwhile(self):
        spec = importlib.util.spec_from_file_location("check_design_file", SCRIPT)
        script = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(script)
        copymode = shutil.copymode

        def touch(path):
            os.utime(path, ns=(0, 0))

        def grow(path):
            status = path.stat()
            path.write_bytes(path.read_bytes() + b"newer")
            os.utime(path, ns=(status.st_atime_ns, status.st_mtime_ns))

        for change in (touch, grow, Path.unlink):
            with self.subTest(change.__name__):
                self.write(snapshots=["1a2b"])
                saved = []

                def save_during_clean(source, target, change=change, saved=saved):
                    copymode(source, target)
                    change(self.file)
                    saved.append(self.file.read_bytes() if self.file.exists() else None)

                output = io.StringIO()
                arguments = [str(SCRIPT), "--clean", str(self.file)]
                with (
                    mock.patch.object(script.shutil, "copymode", save_during_clean),
                    mock.patch.object(sys, "argv", arguments),
                    redirect_stdout(output),
                ):
                    self.assertEqual(script.main(), 1)
                self.assertIn("close it in FigCraft and run `mise run clean:design` again", output.getvalue())
                self.assertEqual([self.file.read_bytes() if self.file.exists() else None], saved)
                self.assertEqual(list(self.file.parent.glob("*.tmp")), [])

    def test_missing_or_damaged_file_gives_one_plain_error(self):
        self.write()
        whole = self.file.read_bytes()
        self.file.unlink()
        for state, content in {
            "does not exist": None,
            "is damaged": whole[: len(whole) // 2],
            "not a FigCraft file": b"",
        }.items():
            if content is not None:
                self.file.write_bytes(content)
            for option in ((), ("--clean",)):
                with self.subTest(state, option=option):
                    result = self.run_script(*option)
                    self.assertEqual((result.returncode, result.stderr), (1, ""))
                    self.assertEqual(len(result.stdout.splitlines()), 1)
                    self.assertIn(f"error: {self.file} ", result.stdout)
                    self.assertIn(state, result.stdout)

    def test_missing_localization_page_fails(self):
        self.write(localization="Languages")
        self.assert_fails(f"page `{LOCALIZATION_PAGE}` is not in the file", "design/sections.toml")

    def test_foreign_text_fails_and_names_the_layer(self):
        for script, text in {
            "Hangul": "설정",
            "Cyrillic": "Тохиргоо",
            "Simplified Chinese": "设置",
            "Traditional Chinese": "繁體",
        }.items():
            with self.subTest(script):
                self.write([text_layer(text, "title")])
                self.assert_fails("page `20 Settings`", "board `Board`", "layer `title`", f"text `{text}`")

    def test_every_kind_of_text_counts(self):
        component = {"type": "instance", "props": {"Label": "설정"}}
        for kind, layer in {
            "name": {"name": "설정", "kind": {"type": "frame"}},
            "property `Label`": {"name": "row", "kind": component},
            "property `Title`": {"name": "row", "props": {"Title": {"type": "text", "default": "설정"}}},
            "annotation": {"name": "row", "annotations": [{"label": "설정"}]},
        }.items():
            with self.subTest(kind):
                self.write([layer])
                self.assert_fails(f"the {kind} `설정`")

    def test_instance_of_a_component_on_the_localization_page_fails(self):
        copy = {"name": "copy", "mirror": True, "source": 30000}
        self.write([copy], localized=[text_layer("설정")])
        self.assert_fails("page `20 Settings`", "text `설정`", "1 errors")

    def test_localization_page_is_skipped(self):
        self.write(localized=[text_layer("설정", "简体中文"), text_layer("Тохиргоо")])
        self.assert_passes()

    def test_language_switcher_labels_and_name_variants_pass(self):
        labels = ["中文", "日", "中", "English", "Prompts", "Stable"]
        names = ["髙橋", "山﨑", "頰", "國學院", "渡邊", "會澤翼", "對馬さん", "觀世", "權藤", "從道", "𠮷野家"]
        name_kanji = ["單", "檢", "狀", "裝", "錄"]
        self.write([text_layer(text) for text in labels + names + name_kanji])
        self.assert_passes()

    def test_japanese_app_copy_passes(self):
        messages = tomllib.loads((ROOT / "crates/dito-core/src/i18n/messages.toml").read_text(encoding="utf-8"))
        copy = list(japanese_messages(messages))
        self.assertGreater(len(copy), 500)
        self.write([text_layer(text) for text in copy])
        self.assert_passes()

    def test_each_exception_allows_only_its_layer_and_text(self):
        for entry in tomllib.loads(EXCEPTIONS.read_text(encoding="utf-8"))["exception"]:
            with self.subTest(entry["layer"]):
                self.write([text_layer(entry["text"], entry["layer"])])
                self.assert_passes()
                self.write([text_layer(entry["text"], "other")])
                self.assert_fails("layer `other`")
                self.write([text_layer(f"{entry['text']}!", entry["layer"])])
                self.assert_fails(f"layer `{entry['layer']}`")

    def test_exception_nothing_needs_is_noted(self):
        self.write()
        exceptions = self.file.with_name("exceptions.toml")
        exceptions.write_text('[[exception]]\nlayer = "title"\ntext = "설정"\n', encoding="utf-8")
        result = self.run_script("--exceptions", exceptions)
        self.assertIn("no layer `title` needs the exception `설정`", result.stdout)


if __name__ == "__main__":
    unittest.main()
