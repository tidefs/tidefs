(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool PeanoNat.

(* Authenticated local record plus the exact quorum row. Stable bytes,
   exclusive originating node and kernel identity are trusted inputs.
   Changing a boot ID in this model ends the prior kernel; moving the
   identity or resuming an earlier kernel is outside this assumption. *)
Record use_record := Use { old_boot : nat; serial : nat; authenticated : bool }.
Definition local_record r current requested locked :=
  authenticated r && locked && (serial r =? requested) && negb (old_boot r =? current).

Inductive row := Open | Recalled | Returned.
Definition commit_recall q majority exact :=
  if majority && exact then match q with Open => Recalled | _ => q end else q.
Definition recover r boot grant locked majority exact q :=
  if local_record r boot grant locked && majority && exact then
    match commit_recall q majority exact with Recalled => true | _ => false end
  else false.

Definition apply_write q (exact : bool) (old new : nat) : nat :=
  match q with Open => if exact then new else old | _ => old end.

Theorem reboot_recovery_requires_original_evidence r boot g lock maj exact q :
  recover r boot g lock maj exact q = true ->
  authenticated r = true /\ lock = true /\ serial r = g /\ old_boot r <> boot /\
  maj = true /\ exact = true /\ commit_recall q maj exact = Recalled.
Proof.
  unfold recover, local_record.
  repeat rewrite andb_assoc.
  destruct (authenticated r) eqn:A, lock, (serial r =? g) eqn:S,
    (old_boot r =? boot) eqn:B, maj, exact, q; cbn; try discriminate.
  all: apply Nat.eqb_eq in S; apply Nat.eqb_neq in B; tauto.
Qed.

Theorem same_boot_cannot_recover r g lock maj exact q :
  recover r (old_boot r) g lock maj exact q = false.
Proof.
  destruct (recover r (old_boot r) g lock maj exact q) eqn:H; auto.
  apply reboot_recovery_requires_original_evidence in H. tauto.
Qed.

Theorem recovery_preserves_the_committed_prefix r boot g lock maj exact q old delayed :
  recover r boot g lock maj exact q = true ->
  apply_write (commit_recall q maj exact) true old delayed = old.
Proof.
  intros H. apply reboot_recovery_requires_original_evidence in H as (_ & _ & _ & _ & _ & _ & H).
  rewrite H. reflexivity.
Qed.

Theorem kernel_loss_is_not_a_recall q exact old next :
  apply_write (commit_recall q false exact) exact old next = apply_write q exact old next.
Proof. reflexivity. Qed.

Example restored_original_node_can_return :
  recover (Use 10 5 true) 11 5 true true true Open = true.
Proof. reflexivity. Qed.
