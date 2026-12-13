(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
Import ListNotations.

(* One Pool owner stages a single wrap-free overwrite. The row quote does
   not assert space for physical writes. Only selection makes either part of
   the successor visible after restart. *)
Record Quote := quote { owner : nat; generation : nat; bound : nat }.
Definition admits active reserved limit := active + reserved <=? limit.
Definition matches q live_owner live_generation actual :=
  (owner q =? live_owner) && (generation q =? live_generation) && (actual <=? bound q).

Theorem admitted_actual_rows_fit active limit q o g actual :
  admits active (bound q) limit = true -> matches q o g actual = true ->
  active + actual <= limit.
Proof. unfold admits, matches. rewrite !andb_true_iff, !Nat.leb_le. lia. Qed.

Theorem refuses_other_selection q o g actual :
  generation q <> g -> matches q o g actual = false.
Proof. unfold matches. intros H. apply Nat.eqb_neq in H. destruct (owner q =? o); now rewrite H. Qed.

Definition recover_pair (selected : bool) (old_root new_root : nat)
  (old_debt added : list nat) :=
  if selected then (new_root, old_debt ++ added) else (old_root, old_debt).

Theorem staged_or_refused_recovers_prior x y old delta :
  recover_pair false x y old delta = (x, old).
Proof. reflexivity. Qed.

Theorem selected_recovers_both x y old delta :
  recover_pair true x y old delta = (y, old ++ delta).
Proof. reflexivity. Qed.

Print Assumptions admitted_actual_rows_fit.
Print Assumptions refuses_other_selection.
Print Assumptions staged_or_refused_recovers_prior.
Print Assumptions selected_recovers_both.

(* The scheduler claims neither file bytes nor a second selector. An idle
   selection moves only the representation of the current ordered debt. *)
Definition freeze_debt {A} (pending : bool) (base frozen active : list A) :=
  if pending then (base, frozen, active)
  else match frozen with [] => (base, active, []) | _ => (base, frozen, active) end.

Definition fold_debt {A} (pending : bool) (base frozen active : list A) :=
  if pending then (base, frozen, active) else (base ++ frozen, [], active).

Definition effective {A} (layers : list A * list A * list A) :=
  let '(base, frozen, active) := layers in base ++ frozen ++ active.

Theorem no_turn_displaces_an_admitted_write {A} (base frozen active : list A) :
  freeze_debt true base frozen active = (base, frozen, active) /\
  fold_debt true base frozen active = (base, frozen, active).
Proof. reflexivity || (split; reflexivity). Qed.

Theorem selected_freeze_then_fold_preserves_order {A} (base active : list A) :
  effective (freeze_debt false base [] active) = effective (base, [], active) /\
  effective (fold_debt false base active []) = effective (base, [], active).
Proof. unfold effective, freeze_debt, fold_debt. now rewrite !app_nil_r. Qed.

Theorem folded_base_does_not_consume_newer_active_credit {A} (base frozen active : list A) :
  let '(_, _, after) := fold_debt false base frozen active in after = active.
Proof. reflexivity. Qed.

Print Assumptions no_turn_displaces_an_admitted_write.
Print Assumptions selected_freeze_then_fold_preserves_order.
Print Assumptions folded_base_does_not_consume_newer_active_credit.
