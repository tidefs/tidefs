(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import Rename.

(* Restricted target: a mode match containing three Option/equality matches.
   No storage effects, recursion, integer arithmetic or unchecked indexing. *)
Record row := Row { none : action; equal : action; different : action }.
Record program := Program { replace : row; noreplace : row; exchange : row }.
Definition compile_row m := Row (plan m Vacant) (plan m Same) (plan m Distinct).
Definition compiled := Program (compile_row Replace) (compile_row NoReplace) (compile_row Exchange).
Definition eval {I : Type} (eq_id : forall x y : I, {x=y}+{x<>y}) p m s (t : option I) :=
  let r := match m with Replace => replace p | NoReplace => noreplace p | Exchange => exchange p end in
  match t with None => none r | Some d => if eq_id s d then equal r else different r end.
Theorem compiled_exact {I : Type} (eq_id : forall x y : I, {x=y}+{x<>y}) m s t a :
  allowed m s t a <-> eval eq_id compiled m s t = a.
Proof.
  rewrite (plan_exact eq_id). destruct m, t as [d|]; cbn;
    try destruct (eq_id s d); reflexivity.
Qed.

Local Open Scope string_scope.
Definition token a := match a with
  | Missing => "Action::Missing" | Exists => "Action::Exists" | Keep => "Action::Keep"
  | Move => "Action::Move" | Swap => "Action::Swap" end.
Definition render_row (r : row) := "match target {
        None => " ++ token (none r) ++ ",
        Some(d) if source == d => " ++ token (equal r) ++ ",
        Some(_) => " ++ token (different r) ++ ",
    },".
Definition render p := "match mode {
    RenameMode::Replace => " ++ render_row (replace p) ++ "
    RenameMode::NoReplace => " ++ render_row (noreplace p) ++ "
    RenameMode::Exchange => " ++ render_row (exchange p) ++ "
}".
Set Printing Width 2000.
Redirect "rename-policy" Eval vm_compute in render compiled.
