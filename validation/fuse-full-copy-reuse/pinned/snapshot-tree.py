# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import hashlib
import json
import os
from pathlib import Path
import stat
import sys

root = Path(sys.argv[1])
for path in [root, *sorted(root.rglob('*'))]:
    info = path.lstat()
    attrs = {name: os.getxattr(path, name, follow_symlinks=False).hex()
             for name in sorted(os.listxattr(path, follow_symlinks=False))}
    image = dict(inode=info.st_ino, mode=info.st_mode, uid=info.st_uid, gid=info.st_gid,
                 nlink=info.st_nlink, xattrs=attrs,
                 mtime_ns=info.st_mtime_ns, ctime_ns=info.st_ctime_ns)
    if stat.S_ISREG(info.st_mode):
        image['size'] = info.st_size
        with path.open('rb') as body:
            image['data'] = hashlib.file_digest(body, 'sha256').hexdigest()
    elif not stat.S_ISDIR(info.st_mode):
        raise ValueError(f'unexpected fixture entry: {path}')
    print(json.dumps([str(path.relative_to(root)), image], sort_keys=True))
