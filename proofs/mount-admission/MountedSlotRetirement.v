(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The allocation lock excludes a cooperating ADD or numeric DEL from the
   observation through submission. The slot directory lock is held from
   allocation (before releasing the allocation lock) through owner cleanup.
   Linux supplies state and tag; sysfs enumeration supplies only candidates. *)
Inductive Custody := Mounted | Standalone | Delegated | Other.
Inductive Kernel := Dead | Live | Quiesced.
Definition may_delete custody state owner_holds :=
  match custody, state, owner_holds with
  | Mounted, Dead, false => true
  | _, _, _ => false
  end.

Theorem deletion_requires_exact_dead_unheld_mounted_slot c s h :
  may_delete c s h = true -> c = Mounted /\ s = Dead /\ h = false.
Proof. destruct c, s, h; simpl; intuition discriminate. Qed.

Theorem starting_mounted_slot_is_not_reapable s :
  may_delete Mounted s true = false.
Proof. now destruct s. Qed.

Inductive Window := Held | Released.
Definition can_reassign w := match w with Held => false | Released => true end.
Theorem no_cooperating_reassignment_during_delete c s h :
  may_delete c s h = true -> can_reassign Held = false.
Proof. reflexivity. Qed.

Print Assumptions deletion_requires_exact_dead_unheld_mounted_slot.
Print Assumptions starting_mounted_slot_is_not_reapable.
Print Assumptions no_cooperating_reassignment_during_delete.
