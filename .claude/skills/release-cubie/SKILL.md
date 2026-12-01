---
name: release-cubie
description: Cut a Cubie release. Turns releases/next.md into releases/X.Y.Z.md, merges it, tags vX.Y.Z, and watches the Mac and Windows release workflows and GitHub release until cubiecall.com serves the new version. Use when the user says "release-cubie", "cut a release", "ship vX.Y.Z" or similar.
---

# Release Cubie

Server and web deploy automatically when changes merge to `main`
(`.github/workflows/deploy.yml`). The Mac and Windows apps ship together from a
`vX.Y.Z` tag on `main` (`.github/workflows/release-mac.yml` and
`.github/workflows/release-windows.yml`). The tag's commit must already contain
`releases/X.Y.Z.md`: `Release Mac app` builds the GitHub release from that file
(format in `releases/README.md`). iPhone TestFlight builds (`make release-ios`)
are separate and not triggered by tags.

Two steps are outward-facing and need the user's explicit yes in this session.
Ask for each one separately, and never assume a yes from earlier:

- **Approve the notes:** before the release PR is merged.
- **Push the tag:** this builds and publishes the Mac and Windows apps to
  production and Sparkle auto-update feeds.

## 1. Check the starting point

- `git fetch origin --tags`, and work from a clean checkout of `origin/main`.
- Server and web must already be green on `main`. Check
  `gh run list --workflow "Deploy server and web" --branch main -L 1`; if it is
  red or still running, stop and report (never tag before the server/web deploy
  finishes — see `docs/DEPLOY.md`).
- No desktop release run may be in progress. Check both:
  - `gh run list --workflow "Release Mac app" -L 3`
  - `gh run list --workflow "Release Windows app" -L 3`
- Last release: `git tag --list 'v*' --sort=-v:refname | head -1`.

## 2. Make sure next.md covers what shipped

- List what merged since the last tag:
  `git log <last-tag>..origin/main --merges --format='%s%n%b'`,
  plus `gh pr view <n>` where a title is unclear.
- Compare that list with `releases/next.md`. If a user-visible change is
  missing, draft an item for it. Changes users never notice (refactors, tests,
  CI, internal tooling) stay out. `AGENTS.md` has the writing rules.
- If `next.md` is empty and nothing user-visible merged, say so and ask whether
  to release anyway. A tag without a notes file still publishes Mac and Windows
  builds, and GitHub generates the release notes for it.

## 3. Pick the version

Suggest one and let the user confirm or change it:

- Minor (`0.4.1` → `0.5.0`) when anything new can be done.
- Patch (`0.4.1` → `0.4.2`) for fixes only.
- Exact `X.Y.Z` only (no leading zeros, no prerelease suffix like `-rc.1` —
  `deploy/mac/ci-metadata.py` refuses anything else).

## 4. Write releases/X.Y.Z.md

1. Create a branch: `release/vX.Y.Z`.
2. Write `releases/X.Y.Z.md`:
   - front matter: `version: X.Y.Z`, `date:` (today, the day you will tag) and
     a short `title`;
   - then `next.md`'s body, polished.
   - Keep the items in order of importance, with `## Smaller improvements` last.
3. If `releases/next/` has screenshots, move them:
   `mkdir -p releases/X.Y.Z && git mv releases/next/* releases/X.Y.Z/`, then
   rewrite `](next/` to `](X.Y.Z/` in `releases/X.Y.Z.md`.
4. Empty `releases/next.md`. Keep the file, with nothing in it.
5. Check the result:
   - `make check-releases` passes;
   - `python3 deploy/release-notes.py X.Y.Z niklucky/cubiecall` prints the
     GitHub release body;
   - `python3 deploy/release-notes.py X.Y.Z --title` prints the headline.
6. Show the user the full file and the list of screenshots, and ask them to
   approve it (the first yes). Apply their edits and show it again until they
   say yes.

## 5. Merge

- Commit `"Release notes for vX.Y.Z"` and open a PR to `main` whose body is the
  notes.
- If any PR checks run, wait for them; then merge with a merge commit
  (`gh pr merge --merge`), the repo's usual way.
- Confirm `Deploy server and web` on `main` is still green (a notes-only merge
  touches only `releases/`, so `deploy.yml` will not re-run unless server/web
  files also changed).

## 6. Tag

Ask the user for the second yes:
`"Tag vX.Y.Z on <merge sha> and release the Mac and Windows apps?"` Then:

```sh
git fetch origin
git tag -a vX.Y.Z -m "vX.Y.Z" <merge sha>
git push origin vX.Y.Z
```

## 7. Watch the releases

Pushing `vX.Y.Z` triggers two workflows in parallel:

1. Find both runs (`headBranch` = `vX.Y.Z`):
   - `gh run list --workflow "Release Mac app" -L 5 --json databaseId,headBranch,status`
   - `gh run list --workflow "Release Windows app" -L 5 --json databaseId,headBranch,status`
2. Watch both in the background with `gh run watch <id> --exit-status`.
   - `Release Mac app` (~35 min): `metadata` → `build` (Apple Silicon + Intel,
     signed & notarized) → `publish` (website archives, Sparkle appcasts,
     live check, GitHub release).
   - `Release Windows app` (~8 min): `metadata` → `build` (x64) → `publish`
     (website zip, live check).
3. If either fails:
   - read `gh run view <id> --log-failed` and report the failing job and cause;
   - do not move or delete the tag;
   - retry with `gh run rerun <id> --failed` (ask before re-running). Do not
     use `gh workflow run`: manual `workflow_dispatch` runs never publish
     (`deploy/mac/ci-metadata.py`).

## 8. Verify

Check each of these, then report them:

- `curl -fsS https://cubiecall.com/api/health` is ok.
- `curl -fsS https://cubiecall.com/download/version.txt` starts with `X.Y.Z (`
  (Mac release live).
- `curl -fsS https://cubiecall.com/download/windows/current/version.txt` starts
  with `X.Y.Z (` (Windows release live).
- `gh release view vX.Y.Z` shows a published release (not a draft, not a
  prerelease), with title `Cubie X.Y.Z: <title>`, notes matching
  `releases/X.Y.Z.md`, and the Mac assets (`Cubie-apple-silicon.zip`,
  `Cubie-intel.zip`, `SHA256SUMS`).
- Every screenshot URL in the release body answers 200 (`curl -fsSI`).

Finally, report the version, the GitHub release URL, both workflow run URLs,
and anything that went wrong along the way.
