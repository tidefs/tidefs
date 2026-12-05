(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import FileRevision.
Local Open Scope string_scope.
Definition operand f := match f with Birth => "birth.get()" | Child => "revision.get()" | Parent => "parent_revision" end.
Fixpoint render_revision r := match r with
  | Return Admit => "Ok(())" | Return Future => "Err(Error::InvalidLeaf)"
  | Return BeforeBirth => "Err(Error::InvalidNamespace)"
  | Less a b yes no => "if " ++ operand a ++ " < " ++ operand b ++ " { " ++ render_revision yes ++ " } else { " ++ render_revision no ++ " }" end.
Set Printing Width 2000.
Redirect "file-revision" Eval vm_compute in render_revision window.
