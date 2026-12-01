# Release notes

One Markdown file per release, named after its version: `0.5.0.md`. This
folder is the only place release notes are written. The GitHub release created
by a `v0.5.0` tag (`.github/workflows/release-mac.yml`) is built directly from
that file.

## Format

```md
---
version: 0.5.0
date: 2026-12-02
title: A short headline for the release
---

Optional intro paragraph.

## First change, in the user's words

One or two sentences on what people can do now.

![Short description](0.5.0/example.png)

## Smaller improvements

- One line each.
```

- Every `## ` heading is one user-facing item; write it for people using Cubie
  (Mac, Windows, iPhone, web), not as a pull-request changelog.
- Versions must be exact `X.Y.Z` (no leading zeros, no prerelease suffix —
  `deploy/mac/ci-metadata.py` refuses anything else).
- Screenshots are optional. Put them in a folder named after the version
  (`releases/0.5.0/`) and link them relatively. Keep them small and focused on
  the control that changed (lower-case `.png`, `.jpg`, `.jpeg`, `.webp`, or
  `.gif`, sample data only, never real rooms or people).
- `make check-releases` (or `python3 deploy/release-notes.py --check`) checks
  every file: front matter, file name, at least one item, no raw HTML or
  reference-style definitions, and that each referenced image exists in its
  folder.

## next.md: notes as work lands

`next.md` collects the notes for whatever ships next. Every change people can
see or use adds or updates an item there in the same pull request (see
`AGENTS.md`). It uses the same body format without front matter: an optional
intro, `## ` items, and optional screenshots in `releases/next/`
(`![Short description](next/example.png)`). It may be empty. GitHub never
publishes it directly; `make check-releases` validates it alongside versioned
files.

## Shipping a release

The `release-cubie` skill (`.claude/skills/release-cubie/SKILL.md`) handles
the full flow; by hand:

1. Make sure `Deploy server and web` on `main` is green first — never tag
   before server and web changes are live (see `docs/DEPLOY.md`).
2. Turn `next.md` into `releases/X.Y.Z.md`: add front matter (today's date and
   a short title), move `releases/next/*` to `releases/X.Y.Z/` and rewrite
   `](next/` to `](X.Y.Z/`, then empty `next.md`. Merge that PR to `main`.
3. `git tag -a vX.Y.Z -m "vX.Y.Z" <merge commit> && git push origin vX.Y.Z`.
   Both `Release Mac app` and `Release Windows app` run from the tag.
4. `Release Mac app` publishes the Mac archives and Sparkle appcasts to
   `cubiecall.com/download/`, then creates (or updates) the GitHub release
   from `releases/X.Y.Z.md`. A tag without a notes file (a quick patch) falls
   back to GitHub's generated notes.
