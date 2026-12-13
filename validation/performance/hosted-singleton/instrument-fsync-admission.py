#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Force one real owner try-lock refusal in each pre-transfer fsync phase."""

import argparse
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('source', type=Path)
args = parser.parse_args()
path = args.source / 'crates/tidefs-local-filesystem/src/lib.rs'
source = path.read_text()
start = source.index('    fn post_new_file_body(')
end = source.index('    /// Join the posted work', start)
part = source[start:end].split('match self.try_borrow_checked()')
assert len(part) == 3, 'expected exactly two pre-transfer owner attempts'
for i in range(2):
    phase = ('capture', 'post')[i]
    part[i] += f'''match {{
                let hold = !close && std::env::var_os("QA_FSYNC_CONTENTION").is_some_and(|arm| {{
                    let arm = std::path::PathBuf::from(arm);
                    std::fs::read_to_string(&arm).ok().as_deref() == Some("{phase}")
                        && std::fs::remove_file(arm).is_ok()
                }});
                let guard = hold.then(|| self.borrow());
                let result = self.try_borrow_checked();
                if hold {{
                    assert!(matches!(result, Err(Errno::EBUSY)));
                    eprintln!("QA_FSYNC_REFUSED {phase}");
                }}
                drop(guard);
                result
            }}'''
path.write_text(source[:start] + ''.join(part) + source[end:])
