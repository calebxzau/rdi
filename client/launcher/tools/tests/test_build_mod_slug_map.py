"""Offline checks for the PCL WikiEntries.txt converter and migration reports."""

from codecs import BOM_UTF8
from contextlib import closing
import json
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest

from tools import build_mod_slug_map as slug_map


def wiki_entries(*lines: str) -> bytes:
    count = sum(bool(line) for line in lines)
    return "\n".join((*lines, "00A" * count, "")).encode("utf-8")


class SlugMapTest(unittest.TestCase):
    def test_round_trip_preserves_aliases_and_lookup(self):
        source = wiki_entries(
            "",
            "Create-Fabric@|Fabric¨Create@|Forge",
            "cf-b@mr-a¨cf-a@mr-z|说明|保留其他说明",
            "advanced-machines¨@advanced-machines-uuum",
            "Same@different",
            "other@SAME",
            "independent-cf",
            "@independent-mr",
            "One,Two@three",
        )
        source = BOM_UTF8 + source.replace(b"\n", b"\r\n")
        groups = slug_map.parse_wiki_entries(source)
        self.assertIn(2, groups)
        self.assertNotIn(1, groups)
        mapped = slug_map.SlugIndex(slug_map.two_sided(groups))
        encoded = slug_map.render_tsv(mapped.groups)
        self.assertEqual(
            encoded,
            b"cf-a|cf-b\tmr-z|mr-a\ncreate|create-fabric\none,two\tthree\n"
            b"other\tsame\nsame\tdifferent\n|advanced-machines\tadvanced-machines-uuum|\n",
        )
        restored = slug_map.parse_tsv(encoded)
        slug_map.verify_round_trip(mapped, restored)
        self.assertEqual(restored.same_slug_conflicts(), ["same"])
        self.assertEqual(restored.lookup(0, "same"), {"kind": "exact", "slug": "different"})
        self.assertEqual(restored.lookup(1, "same"), {"kind": "exact", "slug": "other"})
        self.assertEqual(restored.lookup(0, "create-fabric"), {"kind": "exact", "slug": "create-fabric"})
        self.assertEqual(
            restored.lookup(0, "advanced-machines"),
            {"kind": "candidates", "slugs": ("advanced-machines-uuum",)},
        )
        self.assertEqual(
            restored.lookup(1, "advanced-machines-uuum"),
            {"kind": "candidates", "slugs": ("advanced-machines",)},
        )
        self.assertEqual(restored.lookup(0, "independent-cf"), {"kind": "unknown"})

    def test_input_errors_have_line_numbers(self):
        for raw, error in (
            (b"slug@\n00\n", "line 2: popularity footer"),
            (b"slug@\n00~\n", "line 2, column 3: invalid popularity"),
            (BOM_UTF8 + b"\xff", "line 1: invalid UTF-8"),
            (BOM_UTF8 + b"\n\xff", "line 2: invalid UTF-8"),
            (wiki_entries("slug@", "", "other@¨"), "line 3, alias 2: empty alias"),
            (wiki_entries("@"), "line 1, alias 1: empty alias"),
            (wiki_entries("slug@@"), "line 1, alias 1: more than one @"),
            (wiki_entries("slug\tsecond@"), "line 1, alias 1: invalid slug"),
            (wiki_entries("slug\\second@"), "line 1, alias 1: invalid slug"),
            (wiki_entries("slug/second@"), "line 1, alias 1: invalid slug"),
            (wiki_entries("含中文@"), "line 1, alias 1: invalid slug"),
            (b"slug\rname@\n000", "line 1: expected LF or CRLF"),
        ):
            with self.subTest(raw=raw), self.assertRaisesRegex(ValueError, error):
                slug_map.parse_wiki_entries(raw)

    def test_duplicate_keys_are_checked_before_dropping_single_platform_pages(self):
        for source, error in (
            (wiki_entries("same", "Same"), r"line 2: duplicate curseforge.*first seen on line 1"),
            (wiki_entries("first@same¨second@SAME"), r"line 1: duplicate modrinth.*conflicting"),
            (wiki_entries("same@one", "Same@two"), r"line 2: duplicate curseforge.*conflicting"),
        ):
            with self.subTest(source=source), self.assertRaisesRegex(ValueError, error):
                slug_map.SlugIndex(slug_map.parse_wiki_entries(source))

    def test_malformed_tsv_is_rejected(self):
        for raw, error in (
            (b"one", "end with LF"),
            (b"a|b\tc\n", "mismatched alias counts"),
            (b"a|\tb|\n", "alias has two empty slugs"),
            (b"b|a\tx|y\n", "out of order"),
            (b"b\na\n", "strictly sorted"),
            (b"a\ta\n", "identical columns"),
            (b"a\nA\n", "strictly sorted"),
            (b"A\n", "ASCII lowercase"),
            (b"a\tx\ty\n", "invalid slug"),
            (b"a\tx\r\n", "invalid slug"),
            (b"a|b\t|\n", "both platforms"),
            (b"a\na\tb\n", "duplicate curseforge"),
        ):
            with self.subTest(raw=raw), self.assertRaisesRegex(ValueError, error):
                slug_map.parse_tsv(raw)

    def test_valid_but_mispaired_tsv_fails_round_trip(self):
        original = slug_map.parse_tsv(b"a|b\tz|y\n")
        wrong = slug_map.parse_tsv(b"a|b\ty|z\n")
        with self.assertRaisesRegex(ValueError, "alias pairings differ"):
            slug_map.verify_round_trip(original, wrong)

    def test_legacy_db_comparison(self):
        with tempfile.TemporaryDirectory() as temporary:
            db = Path(temporary) / "legacy #?.db"
            with closing(sqlite3.connect(db)) as connection, connection:
                connection.execute(
                    "CREATE TABLE catalog_project (mcmod_id, platform, normalized_slug)"
                )
                for page, (cf, mr) in enumerate(
                    (
                        ("retained", "retained"),
                        ("candidate-cf", "candidate-mr"),
                        ("different-cf", "different-mr"),
                        ("missing", "legacy-slug\\"),
                    ),
                    1,
                ):
                    connection.executemany(
                        "INSERT INTO catalog_project VALUES (?, ?, ?)",
                        ((page, "CURSEFORGE", cf), (page, "MODRINTH", mr)),
                    )
            original = db.read_bytes()
            new = slug_map.SlugIndex(
                slug_map.parse_wiki_entries(
                    wiki_entries(
                        "retained@",
                        "candidate-cf¨@candidate-mr",
                        "different-cf@new-mr",
                        "new-cf@different-mr",
                        "missing",
                    )
                )
            )
            report = slug_map.compare_legacy(slug_map.read_legacy(db), new)
            self.assertEqual(db.read_bytes(), original)
        self.assertEqual(
            report["summary"],
            {
                "old_simple_pairs": 4,
                "retained_exact": 1,
                "candidate_only": 1,
                "different_pages": 1,
                "missing_slug": 1,
                "added_exact": 2,
            },
        )
        self.assertEqual(report["candidate_only"][0]["new"]["curseforge"]["page"], 2)
        self.assertEqual(report["different_pages"][0]["new"]["modrinth"]["page"], 4)
        self.assertIsNone(report["missing_slug"][0]["new"]["modrinth"]["page"])
        self.assertEqual(report["added_exact"][0]["new"]["modrinth"]["slug"], "new-mr")


@unittest.skipUnless(shutil.which("zstd"), "requires the zstd CLI")
class SlugMapCommandTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.directory = Path(temp.name)
        self.source = self.directory / "WikiEntries.txt"
        self.output = self.directory / "slug map.tsv.zst"
        self.report = self.directory / "diff.json"

    def convert(self, *args):
        return subprocess.run(
            [
                sys.executable,
                slug_map.__file__,
                "--input",
                self.source,
                "--output",
                self.output,
                "--report",
                self.report,
                *args,
            ],
            capture_output=True,
            text=True,
            check=False,
        )

    def test_repeated_generation_and_previous_comparison(self):
        self.source.write_bytes(wiki_entries("old-cf@old-mr", "retained@"))
        first = self.convert()
        self.assertEqual(first.returncode, 0, first.stderr)
        previous_bytes = self.output.read_bytes()

        repeated = self.convert("--previous", self.output)
        self.assertEqual(repeated.returncode, 0, repeated.stderr)
        self.assertEqual(self.output.read_bytes(), previous_bytes)
        report = json.loads(self.report.read_text())
        self.assertEqual(set(report["previous_comparison"]["summary"].values()), {0})

        self.source.write_bytes(wiki_entries("old-cf¨@old-mr", "retained@"))
        updated = self.convert("--previous", self.output)
        self.assertEqual(updated.returncode, 0, updated.stderr)
        self.assertNotEqual(self.output.read_bytes(), previous_bytes)
        report = json.loads(self.report.read_text())["previous_comparison"]
        self.assertEqual(report["removed_exact"], [["old-cf", "old-mr"]])
        self.assertEqual(
            report["changed_lookups"][0],
            {
                "platform": "curseforge",
                "slug": "old-cf",
                "old": {"kind": "exact", "slug": "old-mr"},
                "new": {"kind": "candidates", "slugs": ["old-mr"]},
            },
        )

    def test_failed_validation_preserves_existing_asset(self):
        self.source.write_bytes(wiki_entries("retained@"))
        initial = self.convert()
        self.assertEqual(initial.returncode, 0, initial.stderr)
        output = self.output.read_bytes()
        report = self.report.read_bytes()
        truncated = self.directory / "truncated.tsv.zst"
        truncated.write_bytes(output[:-1])

        for source, previous, error in (
            (wiki_entries("next@@"), self.output, "line 1, alias 1: more than one @"),
            (wiki_entries("next@"), truncated, "zstd:"),
        ):
            self.source.write_bytes(source)
            result = self.convert("--previous", previous)
            self.assertEqual(result.returncode, 1)
            self.assertIn(error, result.stderr)
            self.assertEqual(self.output.read_bytes(), output)
            self.assertEqual(self.report.read_bytes(), report)
