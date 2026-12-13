(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Record Frame := frame { member : nat; offset : nat; birth : nat; digest : nat }.
Definition same expected actual :=
  (member expected =? member actual) && (offset expected =? offset actual) &&
  (birth expected =? birth actual) && (digest expected =? digest actual).
Definition can_read selected expected actual := selected && same expected actual.

Theorem no_read_from_unselected_body expected actual :
  can_read false expected actual = false.
Proof. reflexivity. Qed.

Theorem read_requires_exact_frame selected expected actual :
  can_read selected expected actual = true -> selected = true /\ expected = actual.
Proof.
  unfold can_read, same. repeat rewrite andb_true_iff.
  intros [Selected [[[M O] B] D]].
  repeat rewrite Nat.eqb_eq in *. split; [assumption|].
  destruct expected, actual; cbn in *. congruence.
Qed.
Print Assumptions read_requires_exact_frame.

(* One slot in one arena. Selection, reader pins and worker custody keep
   its address occupied until the Pool can prove it is free. This model
   assumes terminal collection has verified the transfer identity. *)
Inductive Custody := Idle | Transferring | Discarded | Retained.

Definition cancel (terminal : bool) (custody : Custody) :=
  match custody with
  | Transferring => if terminal then Discarded else Transferring
  | other => other
  end.

Definition reusable (selected pinned : bool) (custody : Custody) :=
  negb (selected || pinned) &&
  match custody with Idle | Discarded => true | _ => false end.

Theorem interrupted_slot_stays_occupied_until_terminal selected pinned :
  reusable selected pinned (cancel false Transferring) = false.
Proof. destruct selected, pinned; reflexivity. Qed.

Theorem discarded_slot_can_be_reused_only_if_not_referenced selected pinned :
  reusable selected pinned (cancel true Transferring) = true <->
  selected = false /\ pinned = false.
Proof. destruct selected, pinned; cbn; intuition discriminate. Qed.

Theorem a_new_birth_cannot_satisfy_an_old_reference selected old replacement :
  birth old <> birth replacement -> can_read selected old replacement = false.
Proof.
  intros Distinct. destruct (can_read selected old replacement) eqn:Read; [|reflexivity].
  apply read_requires_exact_frame in Read as [_ Equal]. congruence.
Qed.

Print Assumptions interrupted_slot_stays_occupied_until_terminal.
Print Assumptions discarded_slot_can_be_reused_only_if_not_referenced.
Print Assumptions a_new_birth_cannot_satisfy_an_old_reference.
