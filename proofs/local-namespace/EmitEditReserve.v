(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String Numbers.DecimalString Lists.List.
Require Import EditReserve.
Local Open Scope string_scope.
Definition dec n := NilZero.string_of_uint (Nat.to_uint n).
Definition add (a b:string) := a ++ " + " ++ b.
Definition render_charge := sum_with add "changes as u64" "u64::from(indirect)"
  ("if old.is_none() { " ++ dec (List.length (metadata true)) ++ " } else { " ++ dec (List.length (metadata false)) ++ " }").
Definition both (a b:string) := a ++ " && " ++ b.
Definition le (a b:string) := a ++ " <= " ++ b.
Definition sub (a b:string) := "(" ++ a ++ " - " ++ b ++ ")".
Definition div (a b:string) := a ++ " / " ++ b.
Definition render_fits := fits_with both le sub div "cursor" "limit" "BLOCK" "frames".
Set Printing Width 2000.
Redirect "edit-charge" Eval vm_compute in render_charge.
Redirect "append-fits" Eval vm_compute in render_fits.
