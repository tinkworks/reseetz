#!/usr/bin/env python3
"""Tests for strip.py: markers, edits, dependency refusal and the repository's own markers.
Run by strip.test.sh (scripts/lint.sh `scripts`)."""

import contextlib
import io
import os
import tempfile
import unittest

import strip

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))

TABLE = {
    "a": strip.Component(summary="a", paths=("a", "shared/a.txt"), edits=(strip.Edit("README", "about a, ", ""),), leftovers=(r"\bA\b",)),
    "b": strip.Component(summary="b", paths=("b",), needs=("c",)),
    "c": strip.Component(summary="c"),
}


def markers(text, dropped):
    return strip.strip_markers(text, set(dropped), TABLE, "t")


class Markers(unittest.TestCase):
    def test_a_marked_line_goes_with_its_component_only(self):
        text = "keep\nx = 1 # strip:a\ny = 2 # strip:c\n"
        self.assertEqual(markers(text, ["a"]), "keep\ny = 2 # strip:c\n")
        self.assertEqual(markers(text, []), text)

    def test_a_block_goes_with_both_marker_lines(self):
        text = "1\n// strip:a begin\n2\n3\n// strip:a end\n4\n"
        self.assertEqual(markers(text, ["a"]), "1\n4\n")
        self.assertEqual(markers(text, ["c"]), text)

    def test_blocks_nest(self):
        text = "1\n# strip:a begin\n2\n# strip:c begin\n3\n# strip:c end\n4\n# strip:a end\n5\n"
        self.assertEqual(markers(text, ["c"]), "1\n# strip:a begin\n2\n4\n# strip:a end\n5\n")
        self.assertEqual(markers(text, ["a"]), "1\n5\n")
        self.assertEqual(markers(text, ["a", "c"]), "1\n5\n")

    def test_a_line_with_two_markers_goes_with_either(self):
        text = "x <!-- strip:a --> <!-- strip:c -->\ny\n"
        self.assertEqual(markers(text, ["c"]), "y\n")

    def test_stripping_twice_changes_nothing_more(self):
        text = "1\n# strip:a begin\n2\n# strip:a end\n3 # strip:c\n4 # strip:a\n"
        once = markers(text, ["a"])
        self.assertEqual(markers(once, ["a"]), once)

    def test_bad_markers_are_refused(self):
        for bad in [
            "x # strip:nope\n",
            "# strip:a begin\nx\n",
            "x\n# strip:a end\n",
            "# strip:a begin\n# strip:c begin\n# strip:a end\n# strip:c end\n",
            "# strip:a begin # strip:c\n# strip:a end\n",
        ]:
            with self.assertRaises(strip.StripError, msg=bad):
                markers(bad, ["a"])


class Components(unittest.TestCase):
    def test_unknown_or_empty_components_are_refused(self):
        with self.assertRaises(strip.StripError):
            strip.parse_components("a,zzz", TABLE)
        with self.assertRaises(strip.StripError):
            strip.parse_components(" , ", TABLE)
        self.assertEqual(strip.parse_components("c, a,a", TABLE), ["a", "c"])

    def test_a_kept_component_keeps_what_it_needs(self):
        with self.assertRaisesRegex(strip.StripError, "b needs c"):
            strip.check_needs({"c"}, TABLE)
        strip.check_needs({"b", "c"}, TABLE)
        strip.check_needs({"b"}, TABLE)


class Tree(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory(prefix="reseetz-test-strip-")
        self.root = self.dir.name
        self.write("a/x.rs", "fn main() {}\n")
        self.write("shared/a.txt", "only a\n")
        self.write("shared/both.toml", "k = 1\nv = 2 # strip:a\n")
        self.write("README", "about a, b and c\n")
        self.write("CHANGELOG.md", "- A was added\n")

    def tearDown(self):
        self.dir.cleanup()

    def write(self, rel, text):
        path = os.path.join(self.root, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as f:
            f.write(text)

    def read(self, rel):
        with open(os.path.join(self.root, rel), encoding="utf-8") as f:
            return f.read()

    def test_strip_removes_paths_markers_and_edits_once(self):
        self.assertNotEqual(strip.check(self.root, ["a"], TABLE), [])
        p = strip.plan(self.root, ["a"], TABLE)
        self.assertEqual(p.deletes, ["a", "shared/a.txt"])
        self.assertEqual(sorted(p.rewrites), ["README", "shared/both.toml"])
        strip.apply(self.root, p)
        self.assertFalse(os.path.exists(os.path.join(self.root, "a")))
        self.assertEqual(self.read("shared/both.toml"), "k = 1\n")
        self.assertEqual(self.read("README"), "b and c\n")
        again = strip.plan(self.root, ["a"], TABLE)
        self.assertEqual((again.deletes, again.rewrites), ([], {}))
        # History (CHANGELOG.md) may still name it.
        self.assertEqual(strip.check(self.root, ["a"], TABLE), [])

    def test_check_finds_a_mention_left_behind(self):
        strip.apply(self.root, strip.plan(self.root, ["a"], TABLE))
        self.write("docs/notes.md", "see A\n")
        self.assertEqual(strip.check(self.root, ["a"], TABLE), ["docs/notes.md:1: [a] see A"])

    def test_dry_run_changes_nothing(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = strip.main(["--root", self.root, "--drop", "a", "--dry-run", "--no-cargo"], TABLE)
        self.assertEqual(code, 0)
        self.assertIn("delete  shared/a.txt", out.getvalue())
        self.assertEqual(self.read("README"), "about a, b and c\n")


class Repository(unittest.TestCase):
    def test_every_marker_names_a_component_and_every_block_closes(self):
        # Planning a strip of nothing reads every marker in the repository.
        p = strip.plan(ROOT, [], strip.COMPONENTS)
        self.assertEqual((p.deletes, p.rewrites), ([], {}))

    def test_every_component_names_files_that_exist(self):
        def exists(path):
            return os.path.lexists(os.path.join(ROOT, path))

        # A component whose first path is gone was stripped; what it owned may be gone too.
        stripped = {n for n, c in strip.COMPONENTS.items() if not exists(c.paths[0])}
        gone = [p for n in stripped for p in strip.COMPONENTS[n].paths]
        for name, comp in strip.COMPONENTS.items():
            if name in stripped:
                continue
            for path in comp.paths:
                self.assertTrue(exists(path) or strip.under(path, gone), f"{name}: {path}")
            for e in comp.edits:
                self.assertTrue(exists(e.path) or strip.under(e.path, gone), f"{name}: edit of {e.path}")

    def test_every_edit_matches_alone_or_after_the_components_it_names(self):
        # An edit whose text was reworded would otherwise be skipped silently. Only on the whole
        # template: once a component is gone, another's edit may have its alternative wording.
        if any(not os.path.lexists(os.path.join(ROOT, c.paths[0])) for c in strip.COMPONENTS.values()):
            self.skipTest("a component is already stripped")
        for name, comp in strip.COMPONENTS.items():
            missed = [e for c, e in strip.plan(ROOT, [name], strip.COMPONENTS).unmatched if not e.after]
            self.assertEqual(missed, [], name)
            for e in comp.edits:
                if e.after:
                    p = strip.plan(ROOT, [*e.after, name], strip.COMPONENTS)
                    self.assertNotIn((name, e), p.unmatched, f"{name} after {e.after}")


class MarkerSyntax(unittest.TestCase):
    def test_begin_and_end_are_words_of_their_own(self):
        self.assertEqual(strip.MARKER.findall("# strip:web end-to-end tests"), [("web", "")])
        self.assertEqual(strip.MARKER.findall("x # strip:web end."), [("web", "")])
        self.assertEqual(strip.MARKER.findall("<!-- strip:web end -->"), [("web", "end")])
        self.assertEqual(strip.MARKER.findall("# strip:web begin"), [("web", "begin")])


if __name__ == "__main__":
    unittest.main()
