import importlib.util
import io
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
import sys
import tempfile
import unittest


def load_module():
    path = Path(__file__).with_name("release-notes.py")
    spec = importlib.util.spec_from_file_location("release_notes", path)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


notes = load_module()


class ReleaseNotesTest(unittest.TestCase):
    def test_repo_releases_directory_is_valid(self):
        checked = notes.check_releases_dir()
        self.assertIn("next.md", checked)

    def test_note_splits_into_items_and_rewrites_images(self):
        parsed = notes.parse_release_note(
            "0.5.0.md",
            '---\nversion: 0.5.0\ndate: 2026-12-02\ntitle: "Pokes and Home during a call"\n---\n\n'
            "Intro.\n\n"
            "## First\n\nBody one.\n\n![Shot](0.5.0/shot.png)\n\n"
            "## Second\n\n- a\n- b\n",
        )
        self.assertEqual(parsed.title, "Pokes and Home during a call")
        self.assertEqual(parsed.summary, "Intro.")
        self.assertEqual([item.title for item in parsed.items], ["First", "Second"])
        self.assertEqual(parsed.items[1].body, "- a\n- b")
        self.assertEqual(notes.release_note_images(parsed.items[0].body), ["0.5.0/shot.png"])
        self.assertIn(
            "![Shot](https://x/0.5.0/shot.png)",
            notes.release_note_markdown(parsed, lambda path: f"https://x/{path}"),
        )

        # Every CommonMark title form is preserved and rewritten.
        for title in (
            '"Picker"',
            "'Picker'",
            "(Picker)",
            '"The \\"Home\\" button"',
            "'It\\'s here'",
            "(a \\) b)",
        ):
            markdown = f"![Shot](0.5.0/picker.png {title})"
            self.assertEqual(notes.release_note_images(markdown), ["0.5.0/picker.png"])
            single = notes.ReleaseNote(
                version="0.5.0",
                date="2026-12-02",
                title="T",
                summary="",
                items=[notes.ReleaseNoteItem(title="A", body=markdown)],
            )
            self.assertEqual(
                notes.release_note_markdown(single, lambda path: f"https://x/{path}"),
                f"## A\n\n![Shot](https://x/0.5.0/picker.png {title})\n",
            )

        # Brackets in alt text and alt text repeating the path.
        self.assertEqual(
            notes.release_note_images("![Home [macOS]](0.5.0/shot.png)"),
            ["0.5.0/shot.png"],
        )
        single = notes.ReleaseNote(
            version="0.5.0",
            date="2026-12-02",
            title="T",
            summary="",
            items=[notes.ReleaseNoteItem(title="A", body="![Shot: 0.5.0/shot.png](0.5.0/shot.png)")],
        )
        self.assertEqual(
            notes.release_note_markdown(single, lambda path: f"https://x/{path}"),
            "## A\n\n![Shot: 0.5.0/shot.png](https://x/0.5.0/shot.png)\n",
        )

    def test_malformed_notes_are_refused(self):
        head = "---\nversion: 0.5.0\ndate: 2026-12-02\ntitle: T\n---\n"
        with self.assertRaisesRegex(ValueError, r"0\.5\.0\.md: starts without"):
            notes.parse_release_note("0.5.0.md", "## No front matter\n\nx")
        with self.assertRaisesRegex(ValueError, r"must be named 0\.5\.0\.md"):
            notes.parse_release_note("0.6.0.md", f"{head}## A\n\nx")
        with self.assertRaisesRegex(ValueError, r'no "## " items'):
            notes.parse_release_note("0.5.0.md", f"{head}Only an intro.")
        with self.assertRaisesRegex(ValueError, r"has no text"):
            notes.parse_release_note("0.5.0.md", f"{head}## Empty\n")
        with self.assertRaisesRegex(ValueError, r"must be releases/0\.5\.0/"):
            notes.parse_release_note("0.5.0.md", f"{head}## A\n\n![x](other/x.png)")
        with self.assertRaisesRegex(ValueError, r"date"):
            notes.parse_release_note("0.5.0.md", head.replace("2026-12-02", "Dec 2") + "## A\n\nx")
        with self.assertRaisesRegex(ValueError, r"valid calendar date"):
            notes.parse_release_note("0.5.0.md", head.replace("2026-12-02", "2026-02-30") + "## A\n\nx")
        # Prerelease and leading zeros are rejected (matches ci-metadata.py).
        for bad_version in ("0.5.0-rc.1", "01.2.3", "1.2"):
            with self.subTest(version=bad_version), self.assertRaisesRegex(ValueError, r"is not like 1\.2\.3"):
                notes.parse_release_note(
                    f"{bad_version}.md",
                    head.replace("0.5.0", bad_version) + "## A\n\nx",
                )
        # Image path rules: one folder deep, lower-case, web image extension.
        for bad_image in ("0.5.0/sub/x.png", "0.5.0/Shot.PNG", "0.5.0/x.svg"):
            with self.subTest(image=bad_image), self.assertRaisesRegex(ValueError, r"lower-case name"):
                notes.parse_release_note("0.5.0.md", f"{head}## A\n\n![x]({bad_image})")
        self.assertEqual(
            len(notes.parse_release_note("0.5.0.md", f"{head}## A\n\n![x](./0.5.0/shot-2.webp)").items),
            1,
        )
        # Unreadable image syntax is rejected.
        with self.assertRaisesRegex(ValueError, r"cannot read the image"):
            notes.parse_release_note("0.5.0.md", f"{head}## A\n\n![a [b [c]]](0.5.0/x.png)")
        # Raw HTML is rejected; autolinks and code spans/blocks are allowed.
        with self.assertRaisesRegex(ValueError, r"is HTML"):
            notes.parse_release_note("0.5.0.md", f'{head}## A\n\n<img src="0.5.0/x.png">')
        with self.assertRaisesRegex(ValueError, r"is HTML"):
            notes.parse_release_note("0.5.0.md", f"{head}## A\n\nLine<br/>break")
        self.assertEqual(
            len(
                notes.parse_release_note(
                    "0.5.0.md",
                    f"{head}## A\n\nSee <https://cubiecall.com> and `<Window>`.\n\n```\n<div>ok</div>\n```",
                ).items
            ),
            1,
        )
        # Reference definitions are rejected.
        with self.assertRaisesRegex(ValueError, r"reference definition"):
            notes.parse_release_note(
                "0.5.0.md",
                f"{head}## A\n\n![Shot][s]\n\n[s]: 0.5.0/shot.png",
            )

    def test_next_notes_rules(self):
        empty = notes.parse_next_notes("next.md", "")
        self.assertEqual(empty, notes.NextNotes(summary="", items=[]))
        parsed = notes.parse_next_notes("next.md", "## Poke\n\nInvite over.\n\n![Poke](next/poke.png)\n")
        self.assertEqual([item.title for item in parsed.items], ["Poke"])
        with self.assertRaisesRegex(ValueError, r"must be releases/next/"):
            notes.parse_next_notes("next.md", "## A\n\n![x](0.5.0/x.png)")
        with self.assertRaisesRegex(ValueError, r"front matter"):
            notes.parse_next_notes("next.md", "---\nversion: 0.5.0\n---\n## A\n\nx")

    def test_cli_check_render_title_and_exit_codes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "next.md").write_text("", encoding="utf-8")
            (root / "0.5.0").mkdir()
            (root / "0.5.0" / "poke.png").write_bytes(b"\x89PNG\r\n\x1a\n")
            (root / "0.5.0.md").write_text(
                "---\nversion: 0.5.0\ndate: 2026-12-02\ntitle: Pokes and Home\n---\n\n"
                "## Poke\n\nChime someone over.\n\n![Poke](0.5.0/poke.png)\n",
                encoding="utf-8",
            )

            out, err = io.StringIO(), io.StringIO()
            with redirect_stdout(out), redirect_stderr(err):
                code = notes.main(["--check"], releases_dir=root)
            self.assertEqual(code, 0)

            out, err = io.StringIO(), io.StringIO()
            with redirect_stdout(out), redirect_stderr(err):
                code = notes.main(["0.5.0", "--title"], releases_dir=root)
            self.assertEqual(code, 0)
            self.assertEqual(out.getvalue(), "Pokes and Home\n")

            out, err = io.StringIO(), io.StringIO()
            with redirect_stdout(out), redirect_stderr(err):
                code = notes.main(["0.5.0", "niklucky/cubiecall"], releases_dir=root)
            self.assertEqual(code, 0)
            self.assertIn(
                "![Poke](https://raw.githubusercontent.com/niklucky/cubiecall/v0.5.0/releases/0.5.0/poke.png)",
                out.getvalue(),
            )

            # Missing version exits 3 (so CI falls back to generated notes).
            out, err = io.StringIO(), io.StringIO()
            with redirect_stdout(out), redirect_stderr(err):
                code = notes.main(["0.5.1", "niklucky/cubiecall"], releases_dir=root)
            self.assertEqual(code, 3)

            # Missing image fails with exit 1.
            (root / "0.5.0" / "poke.png").unlink()
            out, err = io.StringIO(), io.StringIO()
            with redirect_stdout(out), redirect_stderr(err):
                code = notes.main(["0.5.0", "niklucky/cubiecall"], releases_dir=root)
            self.assertEqual(code, 1)

            # Orphan image folder fails --check.
            (root / "0.5.0" / "poke.png").write_bytes(b"\x89PNG\r\n\x1a\n")
            (root / "0.9.9").mkdir()
            with self.assertRaisesRegex(ValueError, r"releases/0\.9\.9/ has no 0\.9\.9\.md"):
                notes.check_releases_dir(root)


if __name__ == "__main__":
    unittest.main()
