# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# One fresh, no-sections v2023.05.14 RESULT_BASE/check.log, not stdout.
# _wrapup writes an empty line and date before the summary records.
NR == 1 { blank = ($0 == "") }
NR == 2 { dated = (length($0) != 0) }
NR == 3 { ran = ($0 == "Ran: " row) }
NR == 4 { passed = ($0 == "Passed all 1 tests"); skipped = ($0 == "Not run: " row); failed = ($0 == "Failures: " row) }
NR == 5 { after_skip = ($0 == "Passed all 1 tests"); after_fail = ($0 == "Failed 1 of 1 tests") }
END { exit !(blank && dated && ran && ((expect == "" && NR == 4 && passed) ||
            (expect == "skip" && NR == 5 && skipped && after_skip) ||
            (expect == "fail" && NR == 5 && failed && after_fail))) }
