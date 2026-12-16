(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.
Require Import HostedSelectorPair HostExecutorCompletion.

(* Fixed partition of one host WRITE budget. Worker 0 in protected mode
   can only dispatch selectors; all other workers can only dispatch prefixes.
   Availability includes both dispatch and actual provider service. This model
   does not establish Linux fairness or completion time on a blocked device. *)
Inductive job := Selector | Prefix.
Definition admitted (budget worker : nat) (protected : bool) (j : job) : bool :=
  (worker <? budget) &&
  (if protected then
     match j with Selector => worker =? 0 | Prefix => negb (worker =? 0) end
   else true).

Definition eligible budget worker protected j (busy : nat -> bool) :=
  admitted budget worker protected j && negb (busy worker).

Theorem protected_partition_stays_in_the_write_budget budget worker j :
  admitted budget worker true j = true -> worker < budget.
Proof. unfold admitted. rewrite andb_true_iff, Nat.ltb_lt. intuition. Qed.

Theorem prefix_cannot_take_protected_service budget :
  admitted budget 0 true Prefix = false.
Proof. unfold admitted. simpl. now rewrite andb_false_r. Qed.

Theorem protected_selector_can_dispatch_when_prefix_workers_are_busy budget busy :
  0 < budget -> busy 0 = false -> eligible budget 0 true Selector busy = true.
Proof.
  intros Budget Free. unfold eligible, admitted. rewrite Free.
  assert (Range : (0 <? budget) = true) by now apply Nat.ltb_lt.
  now rewrite Range.
Qed.

Theorem one_shared_budget_with_every_worker_busy_cannot_dispatch budget worker busy :
  (forall id, id < budget -> busy id = true) ->
  eligible budget worker false Selector busy = false.
Proof.
  intros Full. unfold eligible, admitted.
  destruct (worker <? budget) eqn:Range; [|reflexivity].
  apply Nat.ltb_lt in Range. now rewrite (Full _ Range).
Qed.

(* Partitioning dispatch does not change the required owner evidence. *)
Theorem scheduling_does_not_weaken_selector_acceptance budget worker busy s same :
  eligible budget worker true Selector busy && may_apply s same = true ->
  s = verified /\ same = true.
Proof.
  rewrite andb_true_iff. intros [_ MayApply].
  now apply owner_only_applies_exact_verified_completion.
Qed.

Print Assumptions protected_selector_can_dispatch_when_prefix_workers_are_busy.
Print Assumptions scheduling_does_not_weaken_selector_acceptance.
