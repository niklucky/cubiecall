#!/usr/bin/env python3
"""Validate releases/*.md and render GitHub release notes for a version tag.

Usage:
  python3 deploy/release-notes.py --check
  python3 deploy/release-notes.py <version> <owner/repo>
  python3 deploy/release-notes.py <version> --title

Exits 3 when releases/<version>.md does not exist (release-mac.yml then falls
back to GitHub's generated notes).
"""
from __future__ import annotations

from dataclasses import dataclass
from datetime import date as calendar_date
from pathlib import Path
import re
import sys
from typing import Callable
from urllib.parse import quote

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_RELEASES_DIR = REPO_ROOT / "releases"

# Matches deploy/mac/ci-metadata.py: exact X.Y.Z, no leading zeros, no prerelease.
VERSION_RE = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")
FRONT_MATTER_RE = re.compile(r"^---\n([\s\S]*?)\n---(?:\n|$)([\s\S]*)$")
FRONT_MATTER_FIELD_RE = re.compile(r"^([a-z]+):\s*(.*)$")
ITEM_SPLIT_RE = re.compile(r"(?m)^## +")
REF_DEF_RE = re.compile(r"(?m)^ {0,3}\[[^\]]+\]:")
CODE_RE = re.compile(r"```[\s\S]*?```|`[^`\n]*`")
HTML_TAG_RE = re.compile(r"</?[a-z][a-z0-9-]*(?:\s[^>]*)?/?>", re.IGNORECASE)
UNREAD_IMAGE_RE = re.compile(r"!\[[^\n]{0,40}")
ABSOLUTE_URL_RE = re.compile(r"^(?:[a-z][a-z0-9+.-]*:|/)", re.IGNORECASE)

# CommonMark inline image: alt text (escapes and one level of [brackets]
# allowed), destination, then an optional "title", 'title' or (title).
IMAGE_RE = re.compile(
    r"(!\[(?:[^\[\]\\]|\\.|\[[^\[\]]*\])*\]\(\s*<?)"
    r"([^\)\s>]+)"
    r"(>?(?:\s+(?:\"(?:[^\"\\]|\\.)*\"|'(?:[^'\\]|\\.)*'|\((?:[^\)\\]|\\.)*\)))?\s*\))"
)


@dataclass(frozen=True)
class ReleaseNoteItem:
    title: str
    body: str


@dataclass(frozen=True)
class ReleaseNote:
    version: str
    date: str
    title: str
    summary: str
    items: list[ReleaseNoteItem]


@dataclass(frozen=True)
class NextNotes:
    summary: str
    items: list[ReleaseNoteItem]


def is_release_version(value: str) -> bool:
    return VERSION_RE.fullmatch(value) is not None


def _strip_quotes(value: str) -> str:
    if len(value) >= 2 and value[0] == value[-1] and value[0] in ('"', "'"):
        return value[1:-1]
    return value


def release_note_images(markdown: str) -> list[str]:
    """Return relative image paths referenced in Markdown."""
    images: list[str] = []
    for match in IMAGE_RE.finditer(markdown):
        path = match.group(2)
        if path.startswith("./"):
            path = path[2:]
        if not ABSOLUTE_URL_RE.match(path):
            images.append(path)
    return images


def resolve_release_note_images(markdown: str, resolve: Callable[[str], str]) -> str:
    """Rewrite relative image destinations with resolve; keep alt text and titles."""
    def replace(match: re.Match[str]) -> str:
        before, path, after = match.group(1), match.group(2), match.group(3)
        relative = path[2:] if path.startswith("./") else path
        if ABSOLUTE_URL_RE.match(relative):
            return match.group(0)
        return f"{before}{resolve(relative)}{after}"

    return IMAGE_RE.sub(replace, markdown)


def _parse_note_body(file: str, body: str, folder: str) -> tuple[str, list[ReleaseNoteItem]]:
    sections = ITEM_SPLIT_RE.split(body)
    summary = sections.pop(0).strip()
    items: list[ReleaseNoteItem] = []
    for section in sections:
        newline = section.find("\n")
        if newline < 0:
            title, item_body = section.strip(), ""
        else:
            title, item_body = section[:newline].strip(), section[newline + 1 :].strip()
        if not title:
            raise ValueError(f'{file}: an item has an empty "## " title.')
        if not item_body:
            raise ValueError(f'{file}: item "{title}" has no text.')
        items.append(ReleaseNoteItem(title=title, body=item_body))

    definition = REF_DEF_RE.search(body)
    if definition:
        raise ValueError(
            f'{file}: "{definition.group(0).strip()}" is a reference definition; '
            f"write images and links inline, like ![alt]({folder}/shot.png)."
        )

    unread = UNREAD_IMAGE_RE.search(IMAGE_RE.sub("", body))
    if unread:
        raise ValueError(
            f'{file}: cannot read the image at "{unread.group(0)}"; '
            f"write it as ![alt]({folder}/shot.png)."
        )

    html = HTML_TAG_RE.search(CODE_RE.sub("", body))
    if html:
        raise ValueError(
            f'{file}: "{html.group(0)[:40]}" is HTML; '
            f"use Markdown instead, like ![alt]({folder}/shot.png)."
        )

    image_re = re.compile(
        rf"^{re.escape(folder)}/[a-z0-9][a-z0-9._-]*\.(?:png|jpe?g|webp|gif)$"
    )
    combined = "\n".join([summary, *(item.body for item in items)])
    for image in release_note_images(combined):
        if not image_re.fullmatch(image):
            raise ValueError(
                f'{file}: image "{image}" must be releases/{folder}/<lower-case name>.png '
                "(or .jpg, .jpeg, .webp, .gif)."
            )

    return summary, items


def parse_release_note(file: str, text: str) -> ReleaseNote:
    """Parse and validate one versioned release notes file (e.g. 0.5.0.md)."""
    source = text.replace("\r\n", "\n").replace("\r", "\n")
    match = FRONT_MATTER_RE.match(source)
    if not match:
        raise ValueError(f"{file}: starts without a --- front matter block.")

    fields: dict[str, str] = {}
    for line in match.group(1).split("\n"):
        if not line.strip():
            continue
        field = FRONT_MATTER_FIELD_RE.match(line)
        if not field:
            raise ValueError(f'{file}: cannot read front matter line "{line}".')
        fields[field.group(1)] = _strip_quotes(field.group(2).strip())

    version = fields.get("version", "")
    note_date = fields.get("date", "")
    title = fields.get("title", "")

    if not is_release_version(version):
        raise ValueError(f'{file}: version "{version}" is not like 1.2.3.')
    basename = Path(file).name
    if basename != f"{version}.md":
        raise ValueError(f"{file}: the file for version {version} must be named {version}.md.")
    if not DATE_RE.fullmatch(note_date):
        raise ValueError(f'{file}: date "{note_date}" is not like 2026-12-01.')
    try:
        calendar_date.fromisoformat(note_date)
    except ValueError as error:
        raise ValueError(f'{file}: date "{note_date}" is not a valid calendar date.') from error
    if not title:
        raise ValueError(f"{file}: title is missing.")

    summary, items = _parse_note_body(file, match.group(2), version)
    if not items:
        raise ValueError(f'{file}: has no "## " items.')
    return ReleaseNote(version=version, date=note_date, title=title, summary=summary, items=items)


def parse_next_notes(file: str, text: str) -> NextNotes:
    """Parse and validate releases/next.md (no front matter; may be empty)."""
    source = text.replace("\r\n", "\n").replace("\r", "\n")
    if source.startswith("---\n") or source == "---":
        raise ValueError(
            f"{file}: has front matter; next.md gets its version, date and title when it ships."
        )
    summary, items = _parse_note_body(file, source, "next")
    return NextNotes(summary=summary, items=items)


def release_note_markdown(note: ReleaseNote, resolve_image: Callable[[str], str]) -> str:
    """Render the Markdown body for a GitHub release."""
    parts = [note.summary, *(f"## {item.title}\n\n{item.body}" for item in note.items)]
    rendered = "\n\n".join(part for part in parts if part)
    return resolve_release_note_images(rendered, resolve_image) + "\n"


def check_releases_dir(releases_dir: Path = DEFAULT_RELEASES_DIR) -> list[str]:
    """Validate every note and image folder in releases/."""
    if not releases_dir.is_dir():
        raise ValueError(f"{releases_dir}: directory does not exist.")
    if not (releases_dir / "next.md").is_file():
        raise ValueError(f"{releases_dir / 'next.md'}: next.md is missing.")

    checked: list[str] = []
    md_names: set[str] = set()
    for path in sorted(releases_dir.iterdir()):
        if path.is_file() and path.suffix == ".md" and path.name != "README.md":
            md_names.add(path.name)
            text = path.read_text(encoding="utf-8")
            if path.name == "next.md":
                note = parse_next_notes(path.name, text)
            else:
                note = parse_release_note(path.name, text)
            combined = "\n".join([note.summary, *(item.body for item in note.items)])
            for image in release_note_images(combined):
                if not (releases_dir / image).is_file():
                    raise ValueError(f"{path.name}: releases/{image} is missing.")
            checked.append(path.name)

    for path in sorted(releases_dir.iterdir()):
        if path.is_dir() and f"{path.name}.md" not in md_names:
            raise ValueError(f"releases/{path.name}/ has no {path.name}.md.")

    return checked


def main(argv: list[str], releases_dir: Path = DEFAULT_RELEASES_DIR) -> int:
    if len(argv) == 1 and argv[0] == "--check":
        try:
            checked = check_releases_dir(releases_dir)
        except (ValueError, OSError) as error:
            print(f"error: {error}", file=sys.stderr)
            return 1
        print(f"Checked {len(checked)} release note file(s): {', '.join(checked)}")
        return 0

    if len(argv) != 2:
        print(
            "Usage: python3 deploy/release-notes.py --check\n"
            "       python3 deploy/release-notes.py <version> <owner/repo | --title>",
            file=sys.stderr,
        )
        return 2

    version, target = argv
    if not is_release_version(version):
        print(f'error: version "{version}" is not like 1.2.3.', file=sys.stderr)
        return 1

    note_file = releases_dir / f"{version}.md"
    if not note_file.is_file():
        print(f"No release notes for {version} (releases/{version}.md).", file=sys.stderr)
        return 3

    try:
        note = parse_release_note(f"{version}.md", note_file.read_text(encoding="utf-8"))
    except (ValueError, OSError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1

    if target == "--title":
        sys.stdout.write(f"{note.title}\n")
        return 0

    combined = "\n".join([note.summary, *(item.body for item in note.items)])
    for image in release_note_images(combined):
        if not (releases_dir / image).is_file():
            print(f"error: releases/{image} is missing.", file=sys.stderr)
            return 1

    def raw_github_url(path: str) -> str:
        encoded = "/".join(quote(segment, safe="") for segment in path.split("/"))
        return f"https://raw.githubusercontent.com/{target}/v{version}/releases/{encoded}"

    sys.stdout.write(release_note_markdown(note, raw_github_url))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
