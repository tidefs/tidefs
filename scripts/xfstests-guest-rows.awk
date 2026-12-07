# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Decode harness records from a mixed QEMU serial log. Never match a row
# prefix, grep a diagnostic for a verdict, or let PASS mask a later failure.
BEGIN {
    rank["pass"] = 1; rank["skip"] = 2; rank["unsupported"] = 3
    rank["blocked"] = 4; rank["fail"] = 5
}
/^TIDEFS-ROW / {
    sub(/\r$/, "")
    if ($2 !~ /^(PASS|SKIP|UNSUPPORTED|BLOCKED|FAIL):$/ || $3 !~ /^[A-Za-z0-9_.\/-]+$/) next
    status = tolower(substr($2, 1, length($2)-1)); op = $3
    header = "TIDEFS-ROW " $2 " " op
    if (status == "pass" ? $0 != header : index($0, header " -- ") != 1) next
    if (rank[status] <= rank[verdict[op]]) next
    verdict[op] = status
    text = substr($0, length(header) + 5)
    gsub(/[[:cntrl:]]/, " ", text)
    detail[op] = substr(text, 1, 256)
}
END { for (op in verdict) printf "%s\t%s\t%s\n", op, verdict[op], detail[op] }
