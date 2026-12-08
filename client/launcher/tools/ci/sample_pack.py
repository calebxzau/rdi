"""Zips a CurseForge-format test pack for real_join_test: sample_pack.py <pack folder> <output zip>.

The pack folder holds manifest.json and, optionally, an overrides folder. Standard library only.
"""
from pathlib import Path
import sys
import zipfile


def main() -> None:
    source, output = Path(sys.argv[1]), Path(sys.argv[2])
    output.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(output, "w", zipfile.ZIP_DEFLATED) as archive:
        archive.write(source / "manifest.json", "manifest.json")
        archive.writestr("overrides/", "")
        overrides = source / "overrides"
        if overrides.is_dir():
            for file in sorted(overrides.rglob("*")):
                if file.is_file():
                    archive.write(file, file.relative_to(source).as_posix())
    print(output)


if __name__ == "__main__":
    main()
