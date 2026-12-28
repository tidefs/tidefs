(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One carrier request spans at most two leaves. Each payload submitted
   is one whole immutable allocation, never an unchecked substring. *)
Theorem two_paths start blocks : start < 256 -> blocks <= 256 -> start + blocks < 512.
Proof. lia. Qed.
Theorem bounded_bindings blocks slices rows :
  blocks <= 256 -> slices <= blocks -> rows <= slices -> rows <= 256.
Proof. lia. Qed.
Theorem budget_groups rows : rows <= 256 -> (rows + 15) / 16 <= 16.
Proof. intro H. assert ((rows + 15) / 16 < 17).
  { apply Nat.div_lt_upper_bound; lia. } lia. Qed.
Definition accept map paid (births : list bool) := map && paid && forallb (fun b => b) births.
Theorem checked_together m p bs : accept m p bs = true ->
  m = true /\ p = true /\ forall b, In b bs -> b = true.
Proof. unfold accept. rewrite !andb_true_iff, forallb_forall. tauto. Qed.
Theorem no_partial_reply m p head tail : accept m p (head ++ false :: tail) = false.
Proof. unfold accept. rewrite forallb_app. simpl. now rewrite !andb_false_r. Qed.

(* Account for both complete record frames, not just the requested slice. *)
Theorem physical_group_bound rows allocation receipt overhead :
  rows <= 16 -> allocation <= 65536 -> receipt <= 4096 -> overhead <= 4096 ->
  rows * (allocation + receipt + overhead) <= 2097152.
Proof.
  intros Hrows Hallocation Hreceipt Hoverhead.
  eapply Nat.le_trans with (m := 16 * (65536 + 4096 + 4096)).
  - apply Nat.mul_le_mono; [exact Hrows |].
    apply Nat.add_le_mono; [now apply Nat.add_le_mono | exact Hoverhead].
  - apply Nat.leb_le. vm_compute. reflexivity.
Qed.
Print Assumptions two_paths.
Print Assumptions bounded_bindings.
Print Assumptions budget_groups.
Print Assumptions checked_together.
Print Assumptions no_partial_reply.
Print Assumptions physical_group_bound.

(* The locally attached 4 KiB guest owns a Vec through socket framing.
   No hosted completion may be transferred across this uncharged boundary. *)
Module GuestDelivery.
Definition transfer {A : Type} (charged : bool) (payload : A) :=
  if charged then None else Some payload.
Theorem delivery_keeps_charge A charged (payload bytes : A) :
  transfer charged payload = Some bytes -> charged = false /\ payload = bytes.
Proof. destruct charged; cbn; intros H; inversion H. auto. Qed.
Theorem attached_owner_gets_same_buffer A (payload : A) :
  transfer false payload = Some payload.
Proof. reflexivity. Qed.
Print Assumptions delivery_keeps_charge.
Print Assumptions attached_owner_gets_same_buffer.
End GuestDelivery.
