"""Generate and validate the launcher slug map from a local PCL WikiEntries.txt."""

import argparse
from codecs import BOM_UTF8
from collections import defaultdict
from contextlib import closing
from hashlib import sha256
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile


PLATFORMS = ("curseforge", "modrinth")
BASE86 = frozenset(
    "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz/+=!?@#$%^&*()[]{}<>;:',"
)
ZSTD_LEVEL = 19

Alias = tuple[str, str]
Group = tuple[Alias, ...]
Groups = dict[int, Group]


def normalize_slug(slug: str, where: str) -> str:
    if not slug or any(not 33 <= ord(char) <= 126 or char in "@|/\\" for char in slug):
        raise ValueError(f"{where}: invalid slug {slug!r}")
    return slug.lower()


def parse_wiki_entries(raw: bytes) -> Groups:
    raw = raw.removeprefix(BOM_UTF8)
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as error:
        line = raw[:error.start].count(b"\n") + 1
        raise ValueError(f"line {line}: invalid UTF-8") from error
    lines = text.replace("\r\n", "\n").removesuffix("\n").split("\n")
    for number, line in enumerate(lines, 1):
        if "\r" in line:
            raise ValueError(f"line {number}: expected LF or CRLF line endings")

    *entries, popularity = lines
    count = sum(bool(line) for line in entries)
    if not count:
        raise ValueError("WikiEntries.txt has no data lines before the popularity footer")
    if len(popularity) != count * 3:
        raise ValueError(
            f"line {len(lines)}: popularity footer has {len(popularity)} characters, "
            f"expected {count * 3}"
        )
    for column, char in enumerate(popularity, 1):
        if char not in BASE86:
            raise ValueError(
                f"line {len(lines)}, column {column}: invalid popularity character {char!r}"
            )

    groups = {}
    for number, line in enumerate(entries, 1):
        if not line:
            continue
        aliases = []
        for position, raw_alias in enumerate(line.split("¨"), 1):
            where = f"line {number}, alias {position}"
            token = raw_alias.partition("|")[0]
            curseforge, separator, modrinth = token.partition("@")
            if not (curseforge or modrinth):
                raise ValueError(f"{where}: empty alias")
            if "@" in modrinth:
                raise ValueError(f"{where}: more than one @ in {token!r}")
            if curseforge:
                curseforge = normalize_slug(curseforge, where)
            if modrinth:
                modrinth = normalize_slug(modrinth, where)
            elif separator:
                modrinth = curseforge
            aliases.append((curseforge, modrinth))
        groups[number] = tuple(sorted(aliases))
    return groups


def two_sided(groups: Groups) -> Groups:
    return {
        number: group
        for number, group in groups.items()
        if any(curseforge for curseforge, _ in group) and any(modrinth for _, modrinth in group)
    }


class SlugIndex:
    def __init__(self, groups: Groups):
        self.groups = groups
        self.owners = ({}, {})
        self.counterparts = ({}, {})
        self.members = {}
        for number, group in groups.items():
            self.members[number] = tuple(
                tuple(sorted(alias[side] for alias in group if alias[side]))
                for side in range(2)
            )
            for alias in group:
                for side, slug in enumerate(alias):
                    if not slug:
                        continue
                    owner = self.owners[side].get(slug)
                    if owner is not None:
                        previous = self.counterparts[side][slug]
                        reason = f"duplicate {PLATFORMS[side]} slug {slug!r}"
                        if previous != alias[1 - side]:
                            reason += (
                                f" with conflicting counterparts "
                                f"{previous!r} and {alias[1 - side]!r}"
                            )
                        raise ValueError(f"line {number}: {reason} (first seen on line {owner})")
                    self.owners[side][slug] = number
                    self.counterparts[side][slug] = alias[1 - side]

    def lookup(self, side: int, slug: str) -> dict:
        if counterpart := self.counterparts[side].get(slug):
            return {"kind": "exact", "slug": counterpart}
        owner = self.owners[side].get(slug)
        if owner is not None and (candidates := self.members[owner][1 - side]):
            return {"kind": "candidates", "slugs": candidates}
        return {"kind": "unknown"}

    def exact_pairs(self) -> set[Alias]:
        return {
            (slug, opposite) for slug, opposite in self.counterparts[0].items() if opposite
        }

    def same_slug_conflicts(self) -> list[str]:
        cf, mr = self.owners
        return sorted(slug for slug in cf.keys() & mr.keys() if cf[slug] != mr[slug])


def render_tsv(groups: Groups) -> bytes:
    lines = []
    for group in groups.values():
        cf = "|".join(alias[0] for alias in group)
        mr = "|".join(alias[1] for alias in group)
        lines.append(cf if cf == mr else f"{cf}\t{mr}")
    return "".join(f"{line}\n" for line in sorted(lines)).encode("ascii")


def parse_tsv(raw: bytes) -> SlugIndex:
    if not raw or not raw.endswith(b"\n"):
        raise ValueError("slug map must contain at least one row and end with LF")
    groups = {}
    previous = b""
    for number, row in enumerate(raw[:-1].split(b"\n"), 1):
        if row <= previous:
            raise ValueError(f"line {number}: rows must be nonempty and strictly sorted")
        previous = row
        try:
            cf, separator, mr = row.decode("ascii").partition("\t")
        except UnicodeDecodeError as error:
            raise ValueError(f"line {number}: non-ASCII slug map row") from error
        if separator and cf == mr:
            raise ValueError(f"line {number}: identical columns must be written as one")
        left, right = cf.split("|"), (mr if separator else cf).split("|")
        if len(left) != len(right):
            raise ValueError(f"line {number}: mismatched alias counts")
        group = tuple(zip(left, right, strict=True))
        if ("", "") in group:
            raise ValueError(f"line {number}: alias has two empty slugs")
        if not any(left) or not any(right):
            raise ValueError(f"line {number}: expected slugs from both platforms")
        if group != tuple(sorted(group)):
            raise ValueError(f"line {number}: alias pairs are out of order")
        for alias in group:
            for slug in filter(None, alias):
                if normalize_slug(slug, f"line {number}") != slug:
                    raise ValueError(f"line {number}: slug must be ASCII lowercase: {slug!r}")
        groups[number] = group
    return SlugIndex(groups)


def verify_round_trip(original: SlugIndex, restored: SlugIndex) -> None:
    if set(original.members.values()) != set(restored.members.values()):
        raise ValueError("decoded platform slug groups differ from the input")
    if original.exact_pairs() != restored.exact_pairs():
        raise ValueError("decoded alias pairings differ from the input")
    if original.same_slug_conflicts() != restored.same_slug_conflicts():
        raise ValueError("decoded same-slug conflicts differ from the input")
    for side, owners in enumerate(original.owners):
        for slug in owners:
            if original.lookup(side, slug) != restored.lookup(side, slug):
                raise ValueError(f"decoded {PLATFORMS[side]} lookup differs for {slug!r}")


def run_zstd(*args: str, data: bytes = b"") -> bytes:
    process = subprocess.run(
        ["zstd", *args], input=data, capture_output=True, check=False
    )
    if process.returncode:
        raise ValueError(f"zstd: {process.stderr.decode(errors='replace').strip()}")
    return process.stdout


def read_legacy(db: Path) -> SlugIndex:
    groups = defaultdict(list)
    uri = f"{db.resolve().as_uri()}?mode=ro"
    with closing(sqlite3.connect(uri, uri=True)) as connection:
        for page, platform, slug in connection.execute(
            "SELECT mcmod_id, platform, normalized_slug FROM catalog_project"
        ):
            side = PLATFORMS.index(platform.lower())
            groups[page].append((slug, "") if side == 0 else ("", slug))
    if not groups:
        raise ValueError("legacy catalog has no projects")
    return SlugIndex({page: tuple(sorted(group)) for page, group in groups.items()})


def describe_pair(pair: Alias, index: SlugIndex) -> dict:
    return {
        platform: {
            "slug": slug,
            "page": index.owners[side].get(slug),
            "lookup": index.lookup(side, slug),
        }
        for side, (platform, slug) in enumerate(zip(PLATFORMS, pair, strict=True))
    }


def compare_legacy(old: SlugIndex, new: SlugIndex) -> dict:
    old_pairs = {
        (left[0], right[0])
        for left, right in old.members.values()
        if len(left) == len(right) == 1
    }
    new_pairs = new.exact_pairs()
    changes = {"candidate_only": [], "different_pages": [], "missing_slug": []}
    for pair in sorted(old_pairs - new_pairs):
        cf, mr = (new.owners[side].get(slug) for side, slug in enumerate(pair))
        if cf is None or mr is None:
            category = "missing_slug"
        elif cf == mr:
            category = "candidate_only"
        else:
            category = "different_pages"
        changes[category].append({"old": describe_pair(pair, old), "new": describe_pair(pair, new)})
    changes["added_exact"] = [
        {"old": describe_pair(pair, old), "new": describe_pair(pair, new)}
        for pair in sorted(new_pairs - old_pairs)
    ]
    return {
        "summary": {
            "old_simple_pairs": len(old_pairs),
            "retained_exact": len(old_pairs & new_pairs),
            **{category: len(items) for category, items in changes.items()},
        },
        **changes,
    }


def compare_previous(old: SlugIndex, new: SlugIndex) -> dict:
    old_pairs, new_pairs = old.exact_pairs(), new.exact_pairs()
    old_groups, new_groups = set(old.groups.values()), set(new.groups.values())
    changes = {
        "added_exact": sorted(new_pairs - old_pairs),
        "removed_exact": sorted(old_pairs - new_pairs),
        "added_groups": sorted(new_groups - old_groups),
        "removed_groups": sorted(old_groups - new_groups),
        "changed_lookups": [],
    }
    for side, platform in enumerate(PLATFORMS):
        for slug in sorted(old.owners[side].keys() | new.owners[side].keys()):
            before, after = old.lookup(side, slug), new.lookup(side, slug)
            if before != after:
                changes["changed_lookups"].append(
                    {"platform": platform, "slug": slug, "old": before, "new": after}
                )
    return {
        "summary": {category: len(items) for category, items in changes.items()},
        **changes,
    }


def describe_data(data: bytes) -> dict:
    return {"bytes": len(data), "sha256": sha256(data).hexdigest()}


def describe_index(all_pages: SlugIndex, mapped: SlugIndex) -> dict:
    simple = sum(len(cf) == len(mr) == 1 for cf, mr in mapped.members.values())
    conflicts = all_pages.same_slug_conflicts()
    mapped_conflicts = mapped.same_slug_conflicts()
    return {
        "nonempty_pages": len(all_pages.groups),
        "groups": len(mapped.groups),
        "simple_groups": simple,
        "multi_project_groups": len(mapped.groups) - simple,
        "slugs": sum(map(len, mapped.owners)),
        "exact_pairs": len(mapped.exact_pairs()),
        "groups_without_exact_pairs": sum(
            not any(cf and mr for cf, mr in group) for group in mapped.groups.values()
        ),
        "same_slug_conflict_count": len(conflicts),
        "same_slug_conflicts": conflicts,
        "mapped_same_slug_conflict_count": len(mapped_conflicts),
        "mapped_same_slug_conflicts": mapped_conflicts,
    }


def atomic_write(path: Path, data: bytes) -> None:
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as temporary:
        temp_path = Path(temporary.name)
    try:
        temp_path.write_bytes(data)
        os.replace(temp_path, path)
    finally:
        temp_path.unlink(missing_ok=True)


def generate(args: argparse.Namespace) -> dict:
    sources = {path.resolve() for path in (args.input, args.old_db) if path}
    if args.output.resolve() in sources:
        raise ValueError("output must not overwrite WikiEntries.txt or the legacy catalog")
    reserved = sources | {path.resolve() for path in (args.output, args.previous) if path}
    if args.report and args.report.resolve() in reserved:
        raise ValueError("report path must differ from the input, comparison, and output paths")

    source = args.input.read_bytes()
    groups = parse_wiki_entries(source)
    all_pages = SlugIndex(groups)
    mapped = SlugIndex(two_sided(groups))
    plain = render_tsv(mapped.groups)
    compressed = run_zstd(f"-{ZSTD_LEVEL}", "-T1", "-q", "-c", data=plain)
    restored_raw = run_zstd("-d", "-q", "-c", data=compressed)
    verify_round_trip(mapped, parse_tsv(restored_raw))
    if plain != restored_raw:
        raise ValueError("decompressed bytes differ from the canonical TSV")

    report = {
        "input": describe_data(source),
        "tsv": describe_data(plain),
        "zstd": {
            **describe_data(compressed),
            "level": ZSTD_LEVEL,
            "version": run_zstd("--version").decode().strip(),
        },
        "mapping": describe_index(all_pages, mapped),
    }
    if args.old_db:
        report["legacy_comparison"] = compare_legacy(read_legacy(args.old_db), all_pages)
        report["legacy_comparison"]["database"] = describe_data(args.old_db.read_bytes())
    if args.previous:
        previous_plain = run_zstd("-d", "-q", "-c", data=args.previous.read_bytes())
        report["previous_comparison"] = compare_previous(parse_tsv(previous_plain), mapped)
        report["previous_comparison"]["tsv"] = describe_data(previous_plain)
    if args.report:
        atomic_write(args.report, (json.dumps(report, indent=2) + "\n").encode("utf-8"))
    atomic_write(args.output, compressed)
    return report


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--input", type=Path, required=True, help="local WikiEntries.txt")
    parser.add_argument("--output", type=Path, required=True, help="compressed launcher asset")
    parser.add_argument("--old-db", type=Path, help="read-only legacy SQLite migration baseline")
    parser.add_argument("--previous", type=Path, help="previous compressed launcher asset")
    parser.add_argument("--report", type=Path, help="write the full JSON comparison to this path")
    args = parser.parse_args()
    try:
        report = generate(args)
    except (ValueError, OSError, sqlite3.Error) as error:
        parser.exit(1, f"{parser.prog}: {error}\n")
    if args.report:
        report["mapping"].pop("same_slug_conflicts")
        report["mapping"].pop("mapped_same_slug_conflicts")
        for key in ("legacy_comparison", "previous_comparison"):
            if key in report:
                report[key] = report[key]["summary"]
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
