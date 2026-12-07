# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Names which the K7 guest may use as both row identities and artifact keys."""
import json
from pathlib import Path
import re
import sys

# Setup events are unqualified. Keep them out of the selected-row namespace;
# don't infer whether an observation is a test from its status or tier.
GROUP = r'[A-Za-z0-9][A-Za-z0-9_.+-]*'
ROW = re.compile(rf'(?:{GROUP}/[0-9]+|tidefs/[A-Za-z][A-Za-z0-9_.+-]*)')
RANGE = re.compile(rf'({GROUP})/([0-9]+)-(?:({GROUP})/)?([0-9]+)')


def validate(rows):
    if not isinstance(rows, list) or not rows:
        raise ValueError('expected a nonempty list of K7 test rows')
    keys = set()
    for row in rows:
        if not isinstance(row, str) or not ROW.fullmatch(row):
            raise ValueError(f'not a qualified K7 row: {row!r}')
        key = row.replace('/', '_')
        if key in keys:
            raise ValueError(f'repeated row or ambiguous artifact name: {row!r}')
        keys.add(key)


def expand(raw):
    rows = []
    for token in raw.split():
        match = RANGE.fullmatch(token)
        if not match:
            rows.append(token)
            continue
        group, first, other, last = match.groups()
        if other is not None and other != group:
            raise ValueError(f'cross-group xfstests range: {token}')
        start, end = int(first), int(last)
        if not 0 <= end - start <= 999:
            raise ValueError(f'descending or oversized xfstests range: {token}')
        width = max(len(first), len(last))
        rows.extend(f'{group}/{i:0{width}d}' for i in range(start, end + 1))
    validate(rows)
    return rows


if __name__ == '__main__':
    try:
        mode, value = sys.argv[1:]
        if mode == 'expand':
            print(*expand(value), sep='\n')
        elif mode == 'check-json':
            validate(json.loads(Path(value).read_bytes()))
        else:
            raise ValueError('expected expand or check-json')
    except (OSError, ValueError) as err:
        print(f'ERROR: {err}', file=sys.stderr)
        sys.exit(2)
