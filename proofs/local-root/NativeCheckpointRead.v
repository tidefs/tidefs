(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The paired selector and descriptor supply epoch and exact inventory
   bytes; hash and geometry checks are external witnesses. No older
   selection is reconsidered when the chosen inventory fails validation. *)
Inductive row := Historical | Current (birth : nat) | Retired.
Inductive edit := Put (birth : nat) | Remove.
Definition visible r := match r with Current n => Some n | _ => None end.
Definition apply_edit (e : edit) := match e with Put n => Some n | Remove => None end.
Definition select (verified : bool) r (suffix : option edit) :=
  if verified then match suffix with None => visible r | Some e => apply_edit e end
  else None.

Theorem no_fallback_if_selected_inventory_invalid r suffix :
  select false r suffix = None.
Proof. reflexivity. Qed.

Theorem inventory_history_is_not_current suffix :
  select true Historical suffix = select true Retired suffix /\
  select true Historical None = None.
Proof. now destruct suffix. Qed.

Theorem sealed_append_overrides_inventory r e :
  select true r (Some e) = apply_edit e.
Proof. reflexivity. Qed.

(* A retained receipt must have the exact selector birth and not be
   retired, even though its history row is never current in the index.
   Runtime also checks the position, checksum, record and birth digests. *)
Definition receipt (selected found : nat) (retired : bool) :=
  negb retired && Nat.eqb selected found.
Theorem selected_receipt_is_exact_and_unretired selected found retired :
  receipt selected found retired = true <-> retired = false /\ selected = found.
Proof. unfold receipt. now rewrite andb_true_iff, negb_true_iff, Nat.eqb_eq. Qed.

(* The active append walk starts at the inventory's first post-checkpoint
   sequence. A retained birth or stale epoch cannot extend that walk. *)
Definition accepts floor expected epoch sequence observed :=
  Nat.leb floor expected && Nat.eqb sequence expected && Nat.eqb observed epoch.
Theorem old_inventory_birth_cannot_advance_suffix floor expected epoch old observed :
  old < floor -> accepts floor expected epoch old observed = false.
Proof.
  intro H. unfold accepts. destruct (_ <=? _) eqn:E; simpl; auto.
  apply Nat.leb_le in E. assert (old =? expected = false) as N by (apply Nat.eqb_neq; lia).
  now rewrite N.
Qed.
Theorem stale_epoch_cannot_extend_suffix floor expected epoch sequence observed :
  observed <> epoch -> accepts floor expected epoch sequence observed = false.
Proof. intro H. unfold accepts. apply Nat.eqb_neq in H. now rewrite H, andb_false_r. Qed.

Print Assumptions no_fallback_if_selected_inventory_invalid.
Print Assumptions inventory_history_is_not_current.
Print Assumptions sealed_append_overrides_inventory.
Print Assumptions selected_receipt_is_exact_and_unretired.
Print Assumptions old_inventory_birth_cannot_advance_suffix.
Print Assumptions stale_epoch_cannot_extend_suffix.
