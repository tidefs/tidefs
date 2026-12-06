(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require AttrAdmission.
Local Open Scope string_scope.
Definition guard := AttrAdmission.by_target
 (fun bare some=>"match fh { None => " ++ bare ++ ", Some(h) => " ++ some "h" ++ " }")
 (fun d f=>"if ino == ROOT { "++d++" } else { "++f++" }") "true"
 (fun h=>"self.directory_slot("++h++").is_some()") (fun h=>"self.file_slot(ino, "++h++").is_some()").
Set Printing Width 2000.
Redirect "attr-admission" Eval vm_compute in guard.
