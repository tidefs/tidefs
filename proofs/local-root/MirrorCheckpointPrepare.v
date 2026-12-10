(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List.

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

(* Local volume writeback can seal the complete immutable successor graph
   (including the semantic volume root) once before the same selecting
   checkpoint. An exact dependency has both member payloads and receipts
   verified after its seal, or an exact already-durable immutable retry.
   These observations assume one unchanged Pool owner. A failed stage may
   leave unreachable records, not authority to change the selected root. *)
Definition dependency_gate (sealed_a sealed_b : bool) (exact : list bool) :=
  sealed_a && sealed_b && forallb (fun observed => observed) exact.

Definition may_ack_volume sealed_a sealed_b exact a b first second final :=
  dependency_gate sealed_a sealed_b exact && may_ack a b first second final.

Theorem volume_ack_requires_all_dependencies_and_selection
    sealed_a sealed_b exact a b first second final :
  may_ack_volume sealed_a sealed_b exact a b first second final = true ->
  sealed_a = true /\ sealed_b = true /\ Forall (fun x => x = true) exact /\
  first = true /\ second = true /\ final = true /\
  reopen BothSelected a b = Successor.
Proof.
  unfold may_ack_volume, dependency_gate. intros H.
  apply andb_true_iff in H as [D R].
  apply andb_true_iff in D as [Sealed Exact].
  apply andb_true_iff in Sealed as [A B].
  assert (All : Forall (fun x => x = true) exact).
  { rewrite Forall_forall. exact (proj1 (forallb_forall _ _) Exact). }
  apply success_does_not_skip_selection_or_final_barrier in R.
  tauto.
Qed.

Theorem failed_dependencies_withhold_selection a b sealed_a sealed_b exact :
  dependency_gate sealed_a sealed_b exact = false ->
  (if dependency_gate sealed_a sealed_b exact then reopen BothSelected a b
   else reopen NoSelection a b) = Previous.
Proof. now intros ->. Qed.

Print Assumptions volume_ack_requires_all_dependencies_and_selection.
Print Assumptions failed_dependencies_withhold_selection.

(* The shared prepare keeps separate member histories. The dependency list
   names only newly staged immutable records; exact durable retries are
   checked separately. Neither member's extra space can pay for the other. *)
From Stdlib Require Import Arith Lia.

Record shared_prefix := {
  first_birth : nat;
  dependency_count : nat;
  root_birth : nat;
  receipt_birth : nat;
  exact_prefix : bool;
  reclaim_sealed : bool;
  data_budget : nat;
  data_spent : nat;
  held_data : nat
}.

Definition valid_prefix p :=
  (root_birth p =? first_birth p + 2 * dependency_count p)%nat &&
  (receipt_birth p =? S (root_birth p))%nat &&
  exact_prefix p && reclaim_sealed p &&
  (data_spent p + held_data p <=? data_budget p)%nat.

Definition may_select_shared a b left right dependencies_exact :=
  may_select a b && valid_prefix left && valid_prefix right && dependencies_exact.

Lemma valid_prefix_covers_dependency_and_credit p :
  valid_prefix p = true ->
  (forall n, n < dependency_count p ->
    first_birth p + 2 * n < root_birth p /\
    S (first_birth p + 2 * n) < root_birth p) /\
  receipt_birth p = S (root_birth p) /\
  exact_prefix p = true /\ reclaim_sealed p = true /\
  data_spent p + held_data p <= data_budget p.
Proof.
  unfold valid_prefix. intros T.
  repeat rewrite andb_true_iff in T.
  destruct T as [[[[R B] E] D] C].
  apply Nat.eqb_eq in R, B. apply Nat.leb_le in C.
  split; [intros; lia | tauto].
Qed.

Theorem mirror_shared_cut_requires_both_exact_prefixes a b left right deps :
  may_select_shared a b left right deps = true ->
  valid_prefix left = true /\ valid_prefix right = true /\ deps = true /\
  reopen NoSelection a b = Previous /\ reopen ASelected a b = Successor.
Proof.
  unfold may_select_shared. intros T.
  repeat rewrite andb_true_iff in T. destruct T as [[[S L] R] D].
  simpl. now rewrite S.
Qed.

Definition may_ack_shared a b left right deps first second final :=
  may_select_shared a b left right deps && first && second && final.

Theorem mirror_shared_ack_requires_both_selectors_and_final_sync
    a b left right deps first second final :
  may_ack_shared a b left right deps first second final = true ->
  first = true /\ second = true /\ final = true /\
  valid_prefix left = true /\ valid_prefix right = true /\
  reopen BothSelected a b = Successor.
Proof.
  unfold may_ack_shared, may_select_shared. intros T.
  repeat rewrite andb_true_iff in T. destruct T as [[[[[[S L] R] D] F] G] H].
  simpl. now rewrite S.
Qed.

Print Assumptions valid_prefix_covers_dependency_and_credit.
Print Assumptions mirror_shared_cut_requires_both_exact_prefixes.
Print Assumptions mirror_shared_ack_requires_both_selectors_and_final_sync.

(* Each Store has already staged its own funded prefix under the same Pool
   owner. Sealing reads and writes only that Store. A successful outcome
   includes durable bytes and exact readback. Ordered selectors still run
   on the owner, only after it joins any admitted worker. *)
Inductive seal_outcome := Running | Failed | Verified.
Definition completed_exact (outcome : seal_outcome) : bool :=
  match outcome with Verified => true | _ => false end.

Definition may_consume_joins worker_admitted joined left right :=
  (negb worker_admitted || joined) && completed_exact left && completed_exact right.

Lemma prepare_completion_order_does_not_change_admission admitted joined a b :
  may_consume_joins admitted joined a b = may_consume_joins admitted joined b a.
Proof. destruct admitted, joined, a, b; reflexivity. Qed.

Lemma parallel_prepare_never_selects_with_unjoined_or_failed_work
    admitted joined left right :
  may_consume_joins admitted joined left right = true ->
  (admitted = true -> joined = true) /\ left = Verified /\ right = Verified.
Proof.
  unfold may_consume_joins. intros H. repeat rewrite andb_true_iff in H.
  destruct H as [[J L] R].
  split.
  - intros E. now rewrite E in J.
  - destruct left, right; simpl in *; try discriminate; auto.
Qed.

Theorem mirror_join_does_not_ack_before_ordered_selection_and_final_barrier
    admitted joined lresult rresult a b left right deps first second final :
  may_consume_joins admitted joined lresult rresult &&
    may_ack_shared a b left right deps first second final = true ->
  (admitted = true -> joined = true) /\ lresult = Verified /\ rresult = Verified /\
  first = true /\ second = true /\ final = true /\ reopen BothSelected a b = Successor.
Proof.
  intros H. apply andb_true_iff in H as [J A].
  apply parallel_prepare_never_selects_with_unjoined_or_failed_work in J.
  apply mirror_shared_ack_requires_both_selectors_and_final_sync in A. tauto.
Qed.

Print Assumptions prepare_completion_order_does_not_change_admission.
Print Assumptions parallel_prepare_never_selects_with_unjoined_or_failed_work.
Print Assumptions mirror_join_does_not_ack_before_ordered_selection_and_final_barrier.
