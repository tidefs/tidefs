(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String Lists.List.
Require Import EditPublication.
Local Open Scope string_scope.
Definition append_table t := match t with
  | NameTable=>"s.dir = self.stage_fs(id, g, Tree::Names, &encode_names(&s.names, g)?)?;"
  | InodeTable=>"s.table = self.stage_fs(id, g, Tree::Inodes, &encode_linked_inodes(self.member.member.identity, id, g, &s.names, &s.inodes)?)?;" end.
Definition render birth := "{
    " ++ String.concat "
    " (map append_table (tables birth)) ++ "
    self.finish_fs(id, s, g)
}".
Set Printing Width 2000.
Redirect "birth-publication" Eval vm_compute in render true.
Redirect "edit-publication" Eval vm_compute in render false.
