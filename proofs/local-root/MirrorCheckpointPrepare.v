(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* One Pool owner over a complete, unchanged, direct raw mirror. A member
   reports sealed only after its strict barrier (including existing reclaim
   work); it reports exact only after the prepared target and the receipt
   birth/parent are read back. The two histories keep the predecessor until
   selection. Appends need not be atomic or ordered before that barrier. *)
Record member := { sealed : bool; root_exact : bool; prepare_exact : bool }.
Definition verified m := sealed m && root_exact m && prepare_exact m.
Definition may_select a b := verified a && verified b.

Theorem first_selector_requires_both_exact_durable_prepares a b :
  may_select a b = true ->
  sealed a = true /\ root_exact a = true /\ prepare_exact a = true /\
  sealed b = true /\ root_exact b = true /\ prepare_exact b = true.
Proof.
  unfold may_select, verified. intros H.
  apply andb_true_iff in H as [A B].
  apply andb_true_iff in A as [A1 A2]. apply andb_true_iff in A1 as [A0 A1].
  apply andb_true_iff in B as [B1 B2]. apply andb_true_iff in B1 as [B0 B1].
  tauto.
Qed.

(* Each member selection is the existing two-copy decision. 'ASelected'
   means at least one valid successor choice is recoverable on A, not
   that both of its selector writes necessarily completed. The split
   import rule only uses the same prepared successor and its exact parent. *)
Inductive cut := NoSelection | ASelected | BothSelected.
Inductive view := Previous | Successor | Refuse.
Definition reopen state a b :=
  match state with
  | NoSelection => Previous
  | ASelected | BothSelected => if may_select a b then Successor else Refuse
  end.

Theorem incomplete_batch_does_not_replace_predecessor a b :
  reopen NoSelection a b = Previous.
Proof. reflexivity. Qed.

Theorem cut_after_selection_recovers_the_prepared_successor state a b :
  state <> NoSelection -> may_select a b = true -> reopen state a b = Successor.
Proof. destruct state; intros N E; [exfalso; apply N; reflexivity | simpl; now rewrite E | simpl; now rewrite E]. Qed.

Theorem lost_lagging_prepare_refuses_instead_of_rolling_back a b :
  prepare_exact b = false -> reopen ASelected a b = Refuse.
Proof. unfold reopen, may_select, verified. intros H. now rewrite H, !andb_false_r. Qed.

Definition may_ack a b first_complete second_complete final_barrier :=
  may_select a b && first_complete && second_complete && final_barrier.

Theorem success_does_not_skip_selection_or_final_barrier a b first second final :
  may_ack a b first second final = true ->
  first = true /\ second = true /\ final = true /\ reopen BothSelected a b = Successor.
Proof.
  unfold may_ack. intros H.
  apply andb_true_iff in H as [H B].
  apply andb_true_iff in H as [H S].
  apply andb_true_iff in H as [H F].
  simpl. now rewrite H.
Qed.

Print Assumptions first_selector_requires_both_exact_durable_prepares.
Print Assumptions incomplete_batch_does_not_replace_predecessor.
Print Assumptions cut_after_selection_recovers_the_prepared_successor.
Print Assumptions lost_lagging_prepare_refuses_instead_of_rolling_back.
Print Assumptions success_does_not_skip_selection_or_final_barrier.
