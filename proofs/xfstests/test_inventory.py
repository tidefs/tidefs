# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check scoreboard exclusion reporting without running an xfstests row."""
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import inventory


class ScoreboardExclusionTest(unittest.TestCase):
    def test_literal_entries_ignore_comments_and_duplicates(self):
        with tempfile.TemporaryDirectory() as work:
            entries = Path(work) / "exclude"
            entries.write_text("\n # comment\ngeneric/009 # reason\ngeneric/009\nshared/001-a\n")
            self.assertEqual(inventory.scoreboard_exclusions(entries), {"generic/009", "shared/001-a"})

    def test_patterns_are_not_literal_entries(self):
        with tempfile.TemporaryDirectory() as work:
            entries = Path(work) / "exclude"
            entries.write_text("# comment\ngeneric/0.*\n")
            with self.assertRaisesRegex(ValueError, r"exclude:2: expected a literal xfstests row"):
                inventory.scoreboard_exclusions(entries)

    def test_exclusion_does_not_change_default_request_or_gate(self):
        with tempfile.TemporaryDirectory() as work:
            upstream = Path(work)
            rows = upstream / "tests/generic"
            rows.mkdir(parents=True)
            for name in ("Makefile", "009", "009.out"):
                (rows / name).write_text("")
            with (
                patch.object(inventory, "MODELS", {}),
                patch.object(inventory, "guest_defaults", return_value={"generic/009"}),
                patch.object(inventory, "scoreboard_exclusions", return_value={"generic/009"}) as exclusions,
                patch.object(inventory.sp, "check_output", side_effect=[inventory.PIN, "", "009 auto"]),
            ):
                self.assertEqual(list(inventory.inventory(upstream)), [
                    ("generic/009", "auto", "unresolved", "unresolved", "yes", "yes",
                     "", "unmapped", "-", "-", "-", "yes"),
                ])
                exclusions.assert_called_once_with(inventory.ROOT / inventory.SCOREBOARD_EXCLUSIONS)

    def test_inventory_refuses_unregistered_exclusion(self):
        with tempfile.TemporaryDirectory() as work:
            upstream = Path(work)
            (upstream / "tests").mkdir()
            with (
                patch.object(inventory, "MODELS", {}),
                patch.object(inventory, "guest_defaults", return_value=set()),
                patch.object(inventory, "scoreboard_exclusions", return_value={"generic/999"}),
                patch.object(inventory.sp, "check_output", side_effect=[inventory.PIN, "", "001 auto"]),
            ):
                rows = upstream / "tests/generic"
                rows.mkdir()
                for name in ("Makefile", "001", "001.out"):
                    (rows / name).write_text("")
                with self.assertRaisesRegex(ValueError, "unregistered rows: generic/999"):
                    list(inventory.inventory(upstream))


if __name__ == "__main__":
    unittest.main()
