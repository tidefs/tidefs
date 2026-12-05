(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String Lists.List.
Require Import FilesystemTrace.
Local Open Scope string_scope.
Definition execute t := match t with Admit=>"self.live(p)?;" | Verify=>"self.reader.read_frame(&p)" end.
Definition frame := "{
    " ++ String.concat "
    " (map execute frame_effects) ++ "
}".
Definition tree_driver := "{
    let desc = self.visit_frame(manifest)?;
    let (dir, table) = table_refs(id, self.reader.identity, manifest.frame.key.version, &desc)?;
    let (names, linked) = directory_names::read_names(&self.visit_frame(dir)?, dir.frame.key.version)?;
    let bytes = self.visit_frame(table)?;
    let inodes = self.inode_rows(id, table, &bytes, linked)?;
    Ok(Filesystem { manifest, dir, table, names, inodes })
}".
Set Printing Width 2000.
Redirect "visit-frame" Eval vm_compute in frame.
Redirect "filesystem-walk" Eval vm_compute in tree_driver.
