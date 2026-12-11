(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Require Import RebakeValidationWaves.

(* The final-read envelope is never available to either validator. The
   owner can bind it to a new exact root only if the stale attempt is
   known not to have issued the final read. Costs are upper bounds. *)
Theorem two_attempts_and_final_use_one_grant
    original final_reserve first after_first renewal after_renewal final :
  fits final_reserve original ->
  run (minus original final_reserve) first after_first ->
  run after_first renewal after_renewal ->
  fits final final_reserve ->
  forall d, spent first d + spent renewal d + final d + after_renewal d <= original d.
Proof.
  intros Reserve First Renewal Final d.
  pose proof (issued_credit_is_conserved _ _ _ First d) as A.
  pose proof (issued_credit_is_conserved _ _ _ Renewal d) as B.
  specialize (Reserve d). specialize (Final d). unfold minus in A. lia.
Qed.

(* Stage credit is a separate scalar on each member. Verified unused
   credit is not the same as a spent append surviving a stale capture. *)
Theorem one_short_cannot_stage_again original first fresh :
  first <= original -> original < first + fresh ->
  ~ fresh <= original - first.
Proof. lia. Qed.

Inductive Disposition := CleanStale | Indeterminate | Selected | OtherRefusal.
Definition may_renew used outcome final_issued :=
  used = false /\ outcome = CleanStale /\ final_issued = false.

Theorem a_second_renewal_refuses outcome issue : ~ may_renew true outcome issue.
Proof. intros [H _]; discriminate. Qed.

Theorem uncertain_selection_cannot_renew used issue : ~ may_renew used Indeterminate issue.
Proof. intros [_ [H _]]; discriminate. Qed.

Theorem issued_final_read_cannot_rebind used outcome : ~ may_renew used outcome true.
Proof. intros [_ [_ H]]; discriminate. Qed.

Print Assumptions two_attempts_and_final_use_one_grant.
Print Assumptions one_short_cannot_stage_again.
Print Assumptions a_second_renewal_refuses.
Print Assumptions uncertain_selection_cannot_renew.
Print Assumptions issued_final_read_cannot_rebind.

(* The owner distinguishes a stale capture under the same owner from a
   mismatched attempt, replaced evidence, and refusals after a debit. *)
Inductive OwnerDecision :=
| StaleBeforeFinalRead | OtherBeforeFinalRead | RefusedAfterFinalDebit
| Installed | RecoverSelection.

Definition renewal_disposition decision :=
  match decision with
  | StaleBeforeFinalRead => (CleanStale, false)
  | OtherBeforeFinalRead => (OtherRefusal, false)
  | RefusedAfterFinalDebit => (OtherRefusal, true)
  | Installed => (Selected, true)
  | RecoverSelection => (Indeterminate, true)
  end.

Theorem only_same_owner_stale_before_final_read_can_renew used decision :
  let '(disposition, issued) := renewal_disposition decision in
  may_renew used disposition issued <-> used = false /\ decision = StaleBeforeFinalRead.
Proof. destruct decision; simpl; unfold may_renew; intuition discriminate. Qed.

Print Assumptions only_same_owner_stale_before_final_read_can_renew.
