(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia.

(* The token stands for the exact member, batch range, and append identity.
   An allocation carries no evidence. The model assumes the carrier supplies
   the real write, barrier and read results and runs its framing checks. *)
Inductive Scratch :=
| Idle
| PendingAppend (token : nat)
| AppendComplete (token : nat)
| BarrierComplete (token : nat)
| ReadPending (token : nat)
| VerifiedRead (token : nat).

Inductive Step : Scratch -> Scratch -> Prop :=
| Begin token : Step Idle (PendingAppend token)
| WriteFailed token : Step (PendingAppend token) (PendingAppend token)
| WriteCompleted token : Step (PendingAppend token) (AppendComplete token)
| BarrierSucceeded token : Step (AppendComplete token) (BarrierComplete token)
| ReadIssuedAfterBarrier token : Step (BarrierComplete token) (ReadPending token)
| ExactReadChecked token : Step (ReadPending token) (VerifiedRead token)
| ReadFailed token : Step (ReadPending token) Idle
| ChecksConsumed token : Step (VerifiedRead token) Idle.

Theorem only_checked_read_creates_evidence previous token :
  Step previous (VerifiedRead token) -> previous = ReadPending token.
Proof. intro H. inversion H. reflexivity. Qed.

Theorem evidence_requires_exact_completed_batch a b c token :
  Step a b -> Step b c -> Step c (VerifiedRead token) ->
  a = AppendComplete token /\ b = BarrierComplete token /\ c = ReadPending token.
Proof.
  intros Hab Hbc Hc.
  apply only_checked_read_creates_evidence in Hc. subst c.
  inversion Hbc; subst. inversion Hab; subst. auto.
Qed.

Theorem failed_read_cannot_reuse_evidence token next :
  Step (ReadPending token) Idle -> Step Idle next ->
  exists next_token, next = PendingAppend next_token.
Proof. intros _ H. inversion H; subst. eauto. Qed.

(* In the lending arm, the short read allocation remains empty while the
   fitting append allocation becomes the new read destination. *)
Theorem fitting_loan_saves_at_least_the_other_allocation_growth
    append_cap old_read_cap read_len baseline_read_cap :
  old_read_cap < read_len -> read_len <= append_cap -> read_len <= baseline_read_cap ->
  Nat.max append_cap read_len + old_read_cap + (read_len - old_read_cap)
    <= append_cap + baseline_read_cap.
Proof. intros. rewrite Nat.max_l by assumption. lia. Qed.

Print Assumptions evidence_requires_exact_completed_batch.
Print Assumptions failed_read_cannot_reuse_evidence.
Print Assumptions fitting_loan_saves_at_least_the_other_allocation_growth.
