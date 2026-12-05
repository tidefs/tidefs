(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import LookupRefs.
Local Open Scope string_scope.
Fixpoint render_word e := match e with
  | Current => "current" | SatIncrement => "current.saturating_add(1)"
  | SatSubtract => "current.saturating_sub(n)"
  | IfSaturated y z => "if current == u64::MAX { " ++ render_word y ++ " } else { " ++ render_word z ++ " }"
  end.
Definition render_update := "match event {
    Event::EntryReply => " ++ render_word (lower_count EntryReply) ++ ",
    Event::Forget(n) => " ++ render_word (lower_count Forget) ++ ",
}".
Set Printing Width 2000.
Redirect "lookup-update" Eval vm_compute in render_update.
