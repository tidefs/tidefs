(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool.

Inductive phase := Unprepared | Pinned | Verified | Selected.
Definition may_pin shared_view room := shared_view && room.
Definition may_select (p : phase) actual_turn exact_live within_deadline :=
  match p with Verified => (actual_turn && exact_live && within_deadline)%bool | _ => false end.

Theorem no_selection_without_turn p exact timely : may_select p false exact timely = false.
Proof. destruct p; reflexivity. Qed.

Theorem stale_verified_plan_never_selects turn timely : may_select Verified turn false timely = false.
Proof. destruct turn; reflexivity. Qed.

Theorem waiting_does_not_prevent_a_pinned_view : may_pin true true = true.
Proof. reflexivity. Qed.

Print Assumptions no_selection_without_turn.
Print Assumptions stale_verified_plan_never_selects.
Print Assumptions waiting_does_not_prevent_a_pinned_view.
