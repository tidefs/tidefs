(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.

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

(* One already-selected direct mirror handoff per member. The exact
   durable pending row names the still-present old lifetime. A cut at
   an unsealed append can leave only that row, a complete attachment,
   or undecodable media. An attachment is evidence to check against
   the selected receipt and retained roots, not permission to reclaim by
   itself. The model abstracts the frame/parser and the device's sync. *)
Inductive handoff_tail := PendingOnly | ExactAttachment | InvalidTail.

Definition recover_handoff left right a b tail :=
  match tail with
  | InvalidTail => Refuse
  | PendingOnly | ExactAttachment => recover_direct_mirror left right a b
  end.

Definition may_reclaim_handoff (tail : handoff_tail) exact_selected held :=
  match tail with
  | ExactAttachment => exact_selected && negb held
  | _ => false
  end.

Theorem unsealed_handoff_preserves_selection_or_refuses left right a b tail :
  recover_handoff left right a b tail = recover_direct_mirror left right a b \/
  recover_handoff left right a b tail = Refuse.
Proof. destruct tail; simpl; auto. Qed.

Theorem pending_or_unverified_handoff_never_reclaims tail exact held :
  may_reclaim_handoff tail exact held = true ->
  tail = ExactAttachment /\ exact = true /\ held = false.
Proof.
  destruct tail; simpl; try discriminate.
  intros H. apply andb_true_iff in H as [E N].
  apply negb_true_iff in N. auto.
Qed.

(* The duplicate record sync carries no other effects for this case.
   The Store's existing full barrier covers the same final row and tail
   on the same descriptor; acceptance still requires its exact readback.
   An error after I/O can leave complete media without earning an ack. *)
Definition finish_handoff (full_barrier exact_readback : bool) :=
  if full_barrier && exact_readback then Verified else Failed.
Definition may_ack_handoffs selected attached_left attached_right :=
  selected && may_consume_joins false false attached_left attached_right.

Theorem two_existing_full_barriers_and_readbacks_required selected bl br el er :
  may_ack_handoffs selected (finish_handoff bl el) (finish_handoff br er) = true ->
  selected = true /\ bl = true /\ br = true /\ el = true /\ er = true.
Proof. destruct selected, bl, br, el, er; simpl; intuition discriminate. Qed.

Print Assumptions unsealed_handoff_preserves_selection_or_refuses.
Print Assumptions pending_or_unverified_handoff_never_reclaims.
Print Assumptions two_existing_full_barriers_and_readbacks_required.

(* The bounded shared writer can leave canonical history with the raw
   inventories instead of writing new reclaim handoffs. The selected pair
   and every held birth remain mandatory; publishing a new root changes
   neither member's inventory. Other Store work keeps the full Pool drain. *)
Definition covered_mirror_completion direct roster left_exact right_exact left_quiet right_quiet :=
  direct && roster && left_exact && right_exact && left_quiet && right_quiet.

Theorem mirror_coverage_requires_two_exact_quiet_members direct roster a b quiet_a quiet_b :
  covered_mirror_completion direct roster a b quiet_a quiet_b = true ->
  direct = true /\ roster = true /\ a = true /\ b = true /\
  quiet_a = true /\ quiet_b = true.
Proof.
  unfold covered_mirror_completion. repeat rewrite andb_true_iff. tauto.
Qed.

Theorem quiet_mirror_coverage_uses_both_verified_selector_pairs worker joined lr rr left right qa qb :
  may_consume_joins worker joined lr rr &&
  covered_mirror_completion true true (exact_pair left) (exact_pair right) qa qb = true ->
  (worker = true -> joined = true) /\ left = PairVerified /\ right = PairVerified.
Proof.
  intros E. apply andb_true_iff in E as [J C].
  apply parallel_prepare_never_selects_with_unjoined_or_failed_work in J.
  apply mirror_coverage_requires_two_exact_quiet_members in C.
  destruct left, right; simpl in *; intuition discriminate.
Qed.

Print Assumptions mirror_coverage_requires_two_exact_quiet_members.
Print Assumptions quiet_mirror_coverage_uses_both_verified_selector_pairs.

(* The mounted owner may use the same inventory handoff as standalone
   only while it can drive the existing reclaim turn. The Pool still
   checks the direct roster and predecessor epoch, and its final barrier
   still requires both exact choices and quiet Stores. *)
Definition mounted_retirement_owner enabled quiet legacy healthy :=
  enabled && quiet && negb legacy && healthy.

Definition inventory_predecessor_handoff owner local direct current_epoch :=
  owner && local && direct && current_epoch.

Theorem mounted_handoff_needs_retirement_owner e q l w local direct epoch :
  inventory_predecessor_handoff (mounted_retirement_owner e q l w)
    local direct epoch = true ->
  e = true /\ q = true /\ l = false /\ w = true /\
  local = true /\ direct = true /\ epoch = true.
Proof.
  unfold inventory_predecessor_handoff, mounted_retirement_owner.
  repeat rewrite andb_true_iff. rewrite negb_true_iff. tauto.
Qed.

Theorem mounted_handoff_still_needs_both_verified_choices
    e q l w local direct epoch roster a b quiet_a quiet_b :
  inventory_predecessor_handoff (mounted_retirement_owner e q l w) local direct epoch
  && covered_mirror_completion direct roster a b quiet_a quiet_b = true ->
  a = true /\ b = true /\ quiet_a = true /\ quiet_b = true.
Proof.
  rewrite andb_true_iff. intros [_ H].
  apply mirror_coverage_requires_two_exact_quiet_members in H. tauto.
Qed.

Print Assumptions mounted_handoff_needs_retirement_owner.
Print Assumptions mounted_handoff_still_needs_both_verified_choices.

(* An idle worker owns neither member nor storage authority. Each paired
   call reserves the extra worker only for the right-member job. A failure
   on the caller's member does not permit the paired call to return while
   the right-member job may still use the right Store. *)
Definition pair_can_return admitted right_queued right_finished :=
  negb admitted || negb right_queued || right_finished.

Theorem submitted_worker_is_joined_before_return finished :
  pair_can_return true true finished = true -> finished = true.
Proof. exact (fun H => H). Qed.

Definition pair_reports_failure (left_failed right_failed : bool) :=
  if left_failed then Some false else if right_failed then Some true else None.

Theorem joined_pair_keeps_left_failure_priority right_failed :
  pair_reports_failure true right_failed = Some false.
Proof. reflexivity. Qed.

Print Assumptions submitted_worker_is_joined_before_return.
Print Assumptions joined_pair_keeps_left_failure_priority.

(* The selected payload can be a checkpoint or an overwrite with an exact
   parent link. Runtime walks back from the selected receipt, then interprets
   the bounded chain from the checkpoint. A nat stands for an already
   authenticated logical identity (not a hash or physical offset). Verification
   of the receipt, bytes, roster, incarnation and exact birth is independent
   of this logical replay. No separate volume head selects the chain. *)
Module SelectedOverwrite.

Record state := {
  head : nat;
  volume : nat;
  live : nat -> option nat;
  retained : nat -> option nat;
}.

Record entry := {
  parent : nat;
  next : nat;
  target : nat;
  block : nat;
  expected : nat;
  bytes : nat;
}.

Definition apply_entry (s : state) (e : entry) : option state :=
  match live s (block e) with
  | None => None
  | Some old =>
      if Nat.eqb (parent e) (head s) && Nat.ltb (head s) (next e) &&
         Nat.eqb (target e) (volume s) && Nat.eqb (expected e) old then
        Some {| head := next e; volume := volume s;
                live := fun off => if Nat.eqb (block e) off then Some (bytes e) else live s off;
                retained := retained s |}
      else None
  end.

Fixpoint replay (s : state) (log : list entry) : option state :=
  match log with
  | nil => Some s
  | e :: tail =>
      match apply_entry s e with
      | None => None
      | Some after => replay after tail
      end
  end.

Definition from_selected (limit selected : nat) (base : state) (chain : list entry) :=
  if Nat.leb (length chain) limit then
    match replay base chain with
    | Some s => if Nat.eqb (head s) selected then Some s else None
    | None => None
    end
  else None.

Lemma entry_preserves_snapshot_and_allocation s e after :
  apply_entry s e = Some after ->
  retained after = retained s /\
  (forall off, live after off = None <-> live s off = None) /\
  live after (block e) = Some (bytes e) /\
  (forall off, off <> block e -> live after off = live s off).
Proof.
  unfold apply_entry. destruct (live s (block e)) as [old|] eqn:Present;
    try discriminate.
  destruct (_ && _ && _ && _) eqn:Good; try discriminate.
  intros E. inversion E; subst after; clear E. simpl.
  split; [reflexivity |]. split.
  - intros off. destruct (Nat.eqb (block e) off) eqn:Same; [|tauto].
    apply Nat.eqb_eq in Same. subst off. rewrite Present. split; discriminate.
  - split; [now rewrite Nat.eqb_refl |].
    intros off Other. assert (Diff : block e <> off) by congruence.
    now apply Nat.eqb_neq in Diff; rewrite Diff.
Qed.

Theorem selected_replay_preserves_snapshot_and_allocation base chain limit selected after :
  from_selected limit selected base chain = Some after ->
  length chain <= limit /\ head after = selected /\
  retained after = retained base /\
  (forall off, live after off = None <-> live base off = None).
Proof.
  unfold from_selected.
  destruct (Nat.leb (length chain) limit) eqn:Bound; try discriminate.
  destruct (replay base chain) as [s|] eqn:Applied; try discriminate.
  destruct (Nat.eqb (head s) selected) eqn:Head; try discriminate.
  intros E. inversion E; subst s. clear E.
  split; [now apply Nat.leb_le |]. split; [now apply Nat.eqb_eq |].
  clear Head Bound. revert base Applied.
  induction chain as [|e tail IH]; intros base Applied; simpl in Applied.
  - now inversion Applied.
  - destruct (apply_entry base e) as [intermediate|] eqn:Step; try discriminate.
    specialize (IH _ Applied) as [Retained Allocated].
    apply entry_preserves_snapshot_and_allocation in Step as [Same [Holes _]].
    split; [now rewrite Retained, Same |]. intros off. now rewrite Allocated, Holes.
Qed.

Lemma replay_append base prefix tail :
  replay base (prefix ++ tail) =
  match replay base prefix with
  | Some after => replay after tail
  | None => None
  end.
Proof.
  revert base. induction prefix as [|e rest IH]; intros base; simpl; auto.
  destruct (apply_entry base e); auto.
Qed.

(* A checkpoint stores the whole interpreted contents. Its wire identity
   changes on publication; uncovered records in this first variant may not
   straddle that replacement. This result is about the contents at a fully
   folded cut, not permission to accept a suffix with its former parent. *)
Definition fold_as (generation : nat) (s : state) :=
  {| head := generation; volume := volume s; live := live s; retained := retained s |}.

Theorem full_fold_keeps_exact_view base chain covered limit new after :
  replay base chain = Some covered ->
  from_selected limit new (fold_as new covered) nil = Some after ->
  volume after = volume covered /\ live after = live covered /\ retained after = retained covered.
Proof.
  intros _ New.
  change ((if Nat.eqb new new then Some (fold_as new covered) else None) = Some after) in New.
  rewrite Nat.eqb_refl in New.
  now inversion New.
Qed.

Theorem a_missing_selected_tail_does_not_read_the_older_prefix base prefix limit old selected :
  replay base prefix = Some old -> head old <> selected ->
  from_selected limit selected base prefix = None.
Proof.
  unfold from_selected. intros Prefix Older.
  destruct (Nat.leb (length prefix) limit); [|reflexivity].
  rewrite Prefix. now apply Nat.eqb_neq in Older; rewrite Older.
Qed.

(* The lower selector decides which head to admit. Failure at the bound,
   exact-load or replay step returns no state, not the other head. The
   fallback between exact replicas occurs below this interpreter. *)
Definition recover_chain left right a b limit old new base prefix successor :=
  match recover_direct_mirror left right a b with
  | Previous => from_selected limit old base prefix
  | Successor => from_selected limit new base (prefix ++ successor :: nil)
  | Refuse => None
  end.

Theorem completed_mate_repair_does_not_change_replay a b limit old new base prefix successor :
  recover_chain PairVerified Unchanged a b limit old new base prefix successor =
  recover_chain PairVerified PairVerified a b limit old new base prefix successor.
Proof. reflexivity. Qed.

Definition recover_survivor (route_exact : bool) (cursor : selector_cursor)
    limit old new base prefix successor :=
  if route_exact then
    if visible_successor cursor then from_selected limit new base (prefix ++ successor :: nil)
    else from_selected limit old base prefix
  else None.

Theorem after_success_either_exact_authorized_survivor_reads_the_same_prefix
    a b limit old selected base prefix successor after :
  may_ack a b true true true = true ->
  from_selected limit selected base (prefix ++ successor :: nil) = Some after ->
  recover_chain PairVerified PairVerified a b limit old selected base prefix successor = Some after /\
  recover_survivor (verified a) PairVerified limit old selected base prefix successor = Some after /\
  recover_survivor (verified b) PairVerified limit old selected base prefix successor = Some after.
Proof.
  unfold recover_chain, recover_survivor, may_ack. intros Ack Chain.
  repeat rewrite andb_true_r in Ack.
  unfold recover_direct_mirror. cbn [visible_successor orb]. rewrite Ack.
  unfold may_select in Ack. apply andb_true_iff in Ack as [A B].
  now rewrite A, B.
Qed.

(* Physical reclamation consumes the same bounded prefix as import. A fold
   is not reusable space until its exact new selection and detached custody
   are both covered. The quoted byte amounts include framing, head and the
   recovery reserve; they may differ on the two devices. *)
Definition admit spent append fold reserve capacity := spent + append + fold + reserve <= capacity.

Theorem admitted_append_leaves_fold_and_recovery_credit spent append fold reserve capacity :
  admit spent append fold reserve capacity ->
  fold + reserve <= capacity - (spent + append).
Proof. unfold admit. lia. Qed.

Definition may_reuse_fold covered (left right : selector_cursor) held :=
  covered && exact_pair left && exact_pair right && negb held.

Theorem a_split_fold_cannot_reuse_old_chain covered left right held :
  may_reuse_fold covered left right held = true ->
  covered = true /\ left = PairVerified /\ right = PairVerified /\ held = false.
Proof.
  unfold may_reuse_fold. destruct covered, left, right, held; simpl; intuition discriminate.
Qed.

Print Assumptions selected_replay_preserves_snapshot_and_allocation.
Print Assumptions replay_append.
Print Assumptions full_fold_keeps_exact_view.
Print Assumptions a_missing_selected_tail_does_not_read_the_older_prefix.
Print Assumptions completed_mate_repair_does_not_change_replay.
Print Assumptions after_success_either_exact_authorized_survivor_reads_the_same_prefix.
Print Assumptions admitted_append_leaves_fold_and_recovery_credit.
Print Assumptions a_split_fold_cannot_reuse_old_chain.
End SelectedOverwrite.

(* One fixed parent and one exact successor. Can an authorized survivor
   distinguish cuts where the successor is forbidden from those where
   its recovery is mandatory? This does not decide the intervening cuts.
   A location names an independent erasure unit; its value represents all
   exact evidence there. Include the whole observation, not just a header. *)
Module SurvivorDecision.
Import ListNotations.

Definition image := nat -> nat.
Definition changed route (before after : image) :=
  filter (fun i => negb (Nat.eqb (before i) (after i))) route.
Definition visible route lost :=
  filter (fun i => if in_dec Nat.eq_dec i lost then false else true) route.

(* The decoder sees the surviving location identities and their contents,
   not a reply, the writer's RAM or the inaccessible member. *)
Definition separates route budget forbidden required (decode : list nat -> list nat -> view) :=
  forall lost, length lost <= budget ->
  let seen := visible route lost in
  (forall p : image, In p forbidden -> decode seen (map p seen) <> Successor) /\
  (forall a : image, In a required -> decode seen (map a seen) = Successor).

Lemma same_readout route lost p a :
  map p (visible route lost) = map a (visible route lost) <->
  incl (changed route p a) lost.
Proof.
  rewrite map_ext_in_iff. unfold visible, changed, incl.
  split; intros H i I; apply filter_In in I as [R E].
  - apply negb_true_iff, Nat.eqb_neq in E.
    destruct (in_dec Nat.eq_dec i lost) as [L|L]; [exact L|].
    exfalso. apply E, H, filter_In. split; [exact R|].
    now destruct (in_dec Nat.eq_dec i lost).
  - destruct (in_dec Nat.eq_dec i lost) as [L|L]; [discriminate|].
    destruct (Nat.eq_dec (p i) (a i)) as [S|S]; [exact S|].
    exfalso. apply L, H, filter_In. split; [exact R|].
    now apply negb_true_iff, Nat.eqb_neq.
Qed.

(* Existence proof only: the finite list of required images is not a
   runtime lookup table. Payload recovery and authorization are separate. *)
Theorem separation_exact route budget forbidden required :
  NoDup route ->
  ((exists decode, separates route budget forbidden required decode) <->
   forall p a, In p forbidden -> In a required -> budget < length (changed route p a)).
Proof.
  intro D. split.
  - intros [decode Valid] p a P A.
    apply Nat.nle_gt. intro Small.
    destruct (Valid (changed route p a) Small) as [Reject Accept].
    apply (Reject p P).
    rewrite (proj2 (same_readout route _ p a) (incl_refl _)). now apply Accept.
  - intro Far.
    exists (fun seen values =>
      if in_dec (list_eq_dec Nat.eq_dec) values (map (fun a => map a seen) required)
      then Successor else Refuse).
    intros lost Small. cbn zeta. split.
    + intros p P. destruct (in_dec (list_eq_dec Nat.eq_dec) (map p (visible route lost))
        (map (fun a => map a (visible route lost)) required)) as [E|]; [|discriminate].
      apply in_map_iff in E as [a [Same A]]. symmetry in Same.
      apply same_readout in Same.
      exfalso. apply (Nat.lt_irrefl budget).
      eapply Nat.lt_le_trans; [exact (Far p a P A)|].
      exact (Nat.le_trans _ _ _ (NoDup_incl_length (NoDup_filter _ D) Same) Small).
    + intros a A. destruct (in_dec (list_eq_dec Nat.eq_dec) (map a (visible route lost))
        (map (fun b => map b (visible route lost)) required)) as [|N]; [reflexivity|].
      exfalso. apply N, in_map_iff. now exists a.
Qed.

(* On this member the witness already holds the successor in both cuts.
   Only the two normal selectors differ. Losing the other member is
   encoded by leaving it out of the route, not by spending local budget. *)
Definition prepared : image := fun i => if Nat.eqb i 2 then 1 else 0.
Definition selected : image := fun _ => 1.

Example witness_is_not_a_third_difference budget :
  (exists d, separates [0;1;2] budget [prepared] [selected] d) <-> budget < 2.
Proof.
  rewrite separation_exact by (repeat constructor; simpl; intuition discriminate).
  split.
  - intro H. exact (H prepared selected (or_introl eq_refl) (or_introl eq_refl)).
  - intros Small p a [<-|[]] [<-|[]]. exact Small.
Qed.

Print Assumptions separation_exact.
Print Assumptions witness_is_not_a_third_difference.
End SurvivorDecision.
