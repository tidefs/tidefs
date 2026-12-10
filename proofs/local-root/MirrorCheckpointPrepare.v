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

(* On the complete unchanged direct roster, each member starts with two
   exact predecessor choices. Locally, the existing selecting program is
   first copy, sync, verify, then second copy, sync, verify, recheck first.
   FirstDurable abstracts a recoverable new choice, including the case
   where I/O returns an error after it reached media. PairVerified also
   includes the exact final pair readback. The cursor is not a raw parser;
   a damaged or unresolvable chosen candidate is represented by false
   exactness below, never as a weaker Previous observation. *)
Inductive selector_cursor := Unchanged | FirstDurable | PairVerified.
Definition visible_successor cursor :=
  match cursor with Unchanged => false | _ => true end.
Definition exact_pair cursor :=
  match cursor with PairVerified => true | _ => false end.

Definition recover_direct_mirror left right a b :=
  if visible_successor left || visible_successor right then
    if may_select a b then Successor else Refuse
  else Previous.

(* Schedule two disjoint media sequences, not two selecting Pool owners.
   A single member advances locally in the same order as the serial path.
   No new choice is attempted before both funded prepares were proved exact. *)
Definition advance_selector cursor :=
  match cursor with Unchanged => FirstDurable | _ => PairVerified end.
Definition select_one_member (both_prepared run_left : bool) (c : selector_cursor * selector_cursor) :=
  if both_prepared then
    if run_left then (advance_selector (fst c), snd c)
    else (fst c, advance_selector (snd c))
  else c.

Lemma disjoint_selector_steps_commute ready c :
  select_one_member ready true (select_one_member ready false c) =
  select_one_member ready false (select_one_member ready true c).
Proof. destruct ready, c; reflexivity. Qed.

Lemma neither_selector_can_advance_before_prepare c take_left :
  select_one_member false take_left c = c.
Proof. reflexivity. Qed.

Theorem first_selector_on_either_member_is_an_exact_choice on_left a b :
  let c := select_one_member true on_left (Unchanged, Unchanged) in
  (may_select a b = true -> recover_direct_mirror (fst c) (snd c) a b = Successor) /\
  (may_select a b = false -> recover_direct_mirror (fst c) (snd c) a b = Refuse).
Proof.
  destruct on_left;
    cbn [select_one_member advance_selector fst snd
         recover_direct_mirror visible_successor orb];
    split; intros H; now rewrite H.
Qed.

Lemma overlapping_selection_without_a_durable_new_choice_keeps_previous a b :
  recover_direct_mirror Unchanged Unchanged a b = Previous.
Proof. reflexivity. Qed.

(* A returned selector failure cannot acknowledge, including when a peer
   actually advanced. Recovery may still see a valid new choice; a failed
   call never promises that bytes were absent. Roster acceptance includes
   the same existing cross-member receipt check, after joining the worker. *)
Definition mirror_selection_ack a b p q deps worker joined lres rres left right accepted final :=
  may_select_shared a b p q deps && may_consume_joins worker joined lres rres &&
  exact_pair left && exact_pair right && accepted && final.

Theorem overlapped_selection_ack_requires_both_verified_pairs
    a b p q deps worker joined lres rres left right accepted final :
  mirror_selection_ack a b p q deps worker joined lres rres left right accepted final = true ->
  (worker = true -> joined = true) /\ lres = Verified /\ rres = Verified /\
  left = PairVerified /\ right = PairVerified /\ accepted = true /\ final = true /\
  recover_direct_mirror left right a b = Successor.
Proof.
  unfold mirror_selection_ack. intros H. repeat rewrite andb_true_iff in H.
  destruct H as [[[[[P J] L] R] A] F].
  apply parallel_prepare_never_selects_with_unjoined_or_failed_work in J.
  unfold may_select_shared in P. repeat rewrite andb_true_iff in P.
  destruct P as [[[E _] _] _].
  destruct left, right; simpl in *; try discriminate.
  unfold recover_direct_mirror. rewrite E. tauto.
Qed.

Print Assumptions disjoint_selector_steps_commute.
Print Assumptions neither_selector_can_advance_before_prepare.
Print Assumptions first_selector_on_either_member_is_an_exact_choice.
Print Assumptions overlapping_selection_without_a_durable_new_choice_keeps_previous.
Print Assumptions overlapped_selection_ack_requires_both_verified_pairs.

(* The final drain begins only after both local selector pairs and the
   exact roster have been accepted. A pending obsolete-lifetime row
   was sealed with the prepare. Attaching the exact selected receipt to
   that row does not decide the root or, by itself, reuse the old bytes.
   The checked recovery guard below is distinct from acknowledgement:
   one-sided final progress cannot change the selected graph or license
   reclaim on the member whose row is still pending. *)
Inductive handoff_row := Pending | ExactAttachment | InvalidAttachment.
Definition may_consume_handoff roster_exact row :=
  roster_exact && match row with ExactAttachment => true | _ => false end.

Record drain_member := {
  durable_choice : selector_cursor;
  obsolete_row : handoff_row;
}.

(* The restricted drain only advances the receipt-bound row on this
   member. An interrupted or failed drain can keep the row pending;
   a successful durability result is checked separately below. *)
Definition drain_member_step (attached : bool) member :=
  {| durable_choice := durable_choice member;
     obsolete_row := if attached then ExactAttachment else obsolete_row member |}.

Definition recover_after_final_drain a b left right :=
  recover_direct_mirror (durable_choice left) (durable_choice right) a b.

Theorem one_sided_final_progress_does_not_change_the_selected_graph
    a b left right (advance_left attached : bool) :
  let after := if advance_left
    then (drain_member_step attached left, right)
    else (left, drain_member_step attached right) in
  recover_after_final_drain a b (fst after) (snd after) =
  recover_after_final_drain a b left right.
Proof. destruct advance_left; reflexivity. Qed.

Theorem reclaim_lag_does_not_authorize_reuse localselected row :
  may_consume_handoff localselected row = true ->
  localselected = true /\ row = ExactAttachment.
Proof. destruct localselected, row; simpl; intros H; try discriminate; auto. Qed.

Definition may_drain_mirror both_pairs roster_exact ceiling :=
  both_pairs && roster_exact && ceiling.

Definition may_ack_mirror_drain both_pairs roster_exact ceiling admitted joined left right :=
  may_drain_mirror both_pairs roster_exact ceiling &&
  may_consume_joins admitted joined left right.

Theorem final_drain_requires_selected_roster_ceiling_and_both_verified_results
    both_pairs roster_exact ceiling admitted joined left right :
  may_ack_mirror_drain both_pairs roster_exact ceiling admitted joined left right = true ->
  both_pairs = true /\ roster_exact = true /\ ceiling = true /\
  (admitted = true -> joined = true) /\ left = Verified /\ right = Verified.
Proof.
  unfold may_ack_mirror_drain, may_drain_mirror. intros H.
  repeat rewrite andb_true_iff in H. destruct H as [[[P R] C] J].
  apply parallel_prepare_never_selects_with_unjoined_or_failed_work in J. tauto.
Qed.

Print Assumptions one_sided_final_progress_does_not_change_the_selected_graph.
Print Assumptions reclaim_lag_does_not_authorize_reuse.
Print Assumptions final_drain_requires_selected_roster_ceiling_and_both_verified_results.
