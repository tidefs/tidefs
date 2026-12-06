(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import LiveLookup.
Local Open Scope string_scope.
Definition render := "{
    let (names, table) = self.directory(reader, id)?;
    " ++ probe_with (fun key miss hit=>"match " ++ key ++ " {
        None => " ++ miss ++ ",
        Some(inode) => " ++ hit "inode" ++ "
    }") "names.get(name).copied()" "Ok(None)" (fun n=>"{
            let inodes = read_inodes(reader, id, table, &names)?;
            let size = inodes.get(&" ++ n ++ ").ok_or(Error::InvalidNamespace)?.frame.payload_len;
            let links = names.values().filter(|v| **v == " ++ n ++ ").count() as u32;
            Ok(Some(NamedFile { " ++ n ++ ", size, links }))
        }") ++ "
}".
Set Printing Width 2000.
Redirect "live-lookup" Eval vm_compute in render.
