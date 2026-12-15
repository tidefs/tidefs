# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Read the committed prefix of a disposable TideFS voter journal in QA."""
import json


def require(value, message):
    if not value:
        raise RuntimeError(message)


def journal_commands(journal, *, committed_only, candidate=False):
    image = (journal / ('image.next' if candidate else 'image')).read_bytes()
    require(image.startswith(b'TIDERA01'), 'unexpected journal boundary encoding')
    bound = json.loads(image[40:])
    entries = (journal / 'entries').read_bytes()
    at = 0
    while at < bound['end']:
        length = int.from_bytes(entries[at:at+4], 'little')
        record = entries[at+36:at+36+length]
        require(len(record) == length and length >= 17, 'invalid journal record extent')
        index = int.from_bytes(record[8:16], 'little')
        if record[16] == 2 and (not committed_only or index <= bound['committed']['index']):
            payload = record[21:]
            require(len(payload) == int.from_bytes(record[17:21], 'little'), 'invalid normal record')
            yield int.from_bytes(record[:8], 'little'), index, payload
        at += (36 + length + 4095) // 4096 * 4096
    require(at == bound['end'], f'{journal}: record crossed the journal boundary')
