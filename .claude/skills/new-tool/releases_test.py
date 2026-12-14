#!/usr/bin/env python3
"""Tests for releases.py's `pin` and `table`, offline: each way a repository pins a tool, as the
repositories write them today. Run by scripts/template/new-tool-check.sh."""

import unittest

import releases

SHA = "a" * 64
TOOLS_TXT = """\
# tool                 version   crate
cargo-nextest          0.9.152
lock-rules             0.2.0     -
repo-rules             0.2.0     -
"""
TOOLS_SHA256 = f"""\
{SHA}  actionlint_1.7.12_linux_amd64.tar.gz
{SHA}  lock-rules-x86_64-unknown-linux-musl-v0.1.0.tar.gz
{"b" * 64}  lock-rules-x86_64-unknown-linux-musl-v0.2.0.tar.gz
{"c" * 64}  lock-rules-aarch64-apple-darwin-v0.2.0.tar.gz
{"d" * 64}  repo-rules-x86_64-unknown-linux-musl-v0.2.0.tar.gz
"""


class Pinned(unittest.TestCase):
    def test_copies_the_named_tools_lines_and_only_their_pinned_archives(self):
        txt, sums = releases.pinned(TOOLS_TXT, TOOLS_SHA256, ["repo-rules", "lock-rules"])
        self.assertTrue(txt.startswith(releases.PINNED_HEADER))
        self.assertEqual(txt.removeprefix(releases.PINNED_HEADER), "lock-rules             0.2.0     -\nrepo-rules             0.2.0     -\n")
        self.assertEqual(sums.removeprefix(releases.PINNED_HEADER).split(), [
            "b" * 64, "lock-rules-x86_64-unknown-linux-musl-v0.2.0.tar.gz",
            "c" * 64, "lock-rules-aarch64-apple-darwin-v0.2.0.tar.gz",
            "d" * 64, "repo-rules-x86_64-unknown-linux-musl-v0.2.0.tar.gz",
        ])

    def test_a_tool_the_template_does_not_pin_is_an_error(self):
        with self.assertRaises(SystemExit):
            releases.pinned(TOOLS_TXT, TOOLS_SHA256, ["one-unit"])

    def test_a_version_without_an_archive_is_an_error(self):
        with self.assertRaises(SystemExit):
            releases.pinned("repo-rules 0.3.0 -\n", TOOLS_SHA256, ["repo-rules"])


class Uses(unittest.TestCase):
    def test_a_tools_txt_line(self):
        self.assertEqual(releases.uses([TOOLS_TXT], "repo-rules"), {"0.2.0"})

    def test_a_commented_line_or_a_longer_name_is_not_a_pin(self):
        self.assertEqual(releases.uses(["# repo-rules 0.2.0\nmy-repo-rules 0.1.0\n"], "repo-rules"), set())

    def test_a_list_of_name_version_sha256(self):
        text = f"          done <<'TOOLS'\n          lock-rules 0.3.0 {SHA}\n          TOOLS\n"
        self.assertEqual(releases.uses([text], "lock-rules"), {"0.3.0"})

    def test_an_install_scripts_arguments(self):
        text = f"          scripts/install-tool.sh release-plan 0.2.0 {SHA}\n"
        self.assertEqual(releases.uses([text], "release-plan"), {"0.2.0"})

    def test_a_release_download_url(self):
        text = f"scripts/install-tool.sh repo-rules {SHA} \\\n  https://github.com/o/repo-rules/releases/download/v0.3.0/repo-rules-x86_64-unknown-linux-musl-v0.3.0.tar.gz\n"
        self.assertEqual(releases.uses([text], "repo-rules"), {"0.3.0"})

    def test_an_action_with_its_version_or_only_a_commit(self):
        sha = "1c8b2a2177016a0659cbd1f4195477ceb609ba4c"
        self.assertEqual(releases.uses([f"      - uses: o/ci-setup@{sha} # 0.2.0\n"], "ci-setup"), {"0.2.0"})
        self.assertEqual(releases.uses([f"      - uses: o/ci-setup@{sha} # v0.2.0\n"], "ci-setup"), {"0.2.0"})
        self.assertEqual(releases.uses([f"        uses: o/ci-verdict/red-main@{sha} # main after 0.3.0\n"], "ci-verdict"), {"commit 1c8b2a2"})
        self.assertEqual(releases.uses([f"      - uses: o/ci-setup@{sha}\n"], "ci-setup"), {"commit 1c8b2a2"})

    def test_two_files_at_two_versions(self):
        self.assertEqual(releases.uses([TOOLS_TXT, f"lock-rules 0.3.0 {SHA}"], "lock-rules"), {"0.2.0", "0.3.0"})


class ReadRepo(unittest.TestCase):
    def test_a_repository_it_cannot_read_is_an_error_not_a_row_that_uses_nothing(self):
        with self.assertRaises(SystemExit) as e:
            releases.read_repo("kaeawc/gone", api=lambda *args: None)
        self.assertIn("can't read kaeawc/gone", str(e.exception.code))

    def test_a_file_it_cannot_read_is_an_error(self):
        answers = {"tree": "ci/tools.txt\nREADME.md\n"}
        api = lambda *args: answers["tree"] if "trees" in args[0] else None
        with self.assertRaises(SystemExit):
            releases.read_repo("kaeawc/x", api=api)

    def test_reads_only_the_files_that_may_pin_a_tool(self):
        seen = []

        def api(*args):
            if "trees" in args[0]:
                return "ci/tools.txt\nREADME.md\n.github/workflows/ci.yml\n"
            seen.append(args[-1])
            return "text"

        self.assertEqual(releases.read_repo("kaeawc/x", api=api), ["text", "text"])
        self.assertEqual(seen, ["repos/kaeawc/x/contents/ci/tools.txt", "repos/kaeawc/x/contents/.github/workflows/ci.yml"])


class Table(unittest.TestCase):
    def test_the_table(self):
        files = {
            "o/rust-build": [TOOLS_TXT, "uses: o/ci-setup@1c8b2a2177016a0659cbd1f4195477ceb609ba4c # 0.2.0"],
            "o/repo-rules": [f"lock-rules 0.5.1 {SHA}", "repo-rules 0.1.0 -"],
            "o/ci-setup": [""],
        }
        latest = {"ci-setup": "0.2.0", "lock-rules": "0.5.1", "repo-rules": "0.3.0", "one-unit": "0.2.0", "ci-verdict": "0.3.0", "release-plan": None}
        self.assertEqual(releases.table(files, latest), (
            "| | Uses | Doesn't use yet |\n"
            "| --- | --- | --- |\n"
            "| rust-build | ci-setup 0.2.0, lock-rules 0.2.0 (latest 0.5.1), repo-rules 0.2.0 (latest 0.3.0) | ci-verdict, one-unit, release-plan |\n"
            "| repo-rules | lock-rules 0.5.1 | ci-setup, ci-verdict, one-unit, release-plan |\n"
            "| ci-setup | none | ci-verdict, lock-rules, one-unit, release-plan, repo-rules |\n"
        ))

    def test_a_cell_names_what_is_newer(self):
        self.assertEqual(releases.cell("t", {"0.2.0", "0.10.0"}, "0.10.0"), "t 0.2.0/0.10.0 (latest 0.10.0)")
        self.assertEqual(releases.cell("t", {"commit abc1234"}, "0.1.0"), "t commit abc1234 (latest 0.1.0)")
        self.assertEqual(releases.cell("t", {"0.1.0"}, None), "t 0.1.0 (no release)")


if __name__ == "__main__":
    unittest.main()
