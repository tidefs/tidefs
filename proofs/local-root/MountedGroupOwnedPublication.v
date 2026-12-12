From Stdlib Require Import Arith Bool Lia List ZArith.
Import ListNotations.

(* The owner retains the old buffer and its exact claim until the selected
   root names the candidate. A clean refusal keeps the same owner state. *)
Inductive attempt := Refused | Uncertain | Selected.
Definition visible {A} (outcome : attempt) (old incoming : list A) :=
  match outcome with Selected => old ++ incoming | _ => old end.
Definition admitted (outcome : attempt) :=
  match outcome with Selected => true | _ => false end.
Definition retryable (outcome : attempt) :=
  match outcome with Refused => true | _ => false end.

Theorem no_appended_bytes_or_lost_prefix_on_refusal A (old incoming : list A) :
  visible Refused old incoming = old /\ admitted Refused = false.
Proof. split; reflexivity. Qed.

Theorem acknowledged_group_selects_the_whole_prefix A outcome (old new : list A) :
  admitted outcome = true -> visible outcome old new = old ++ new.
Proof. destruct outcome; cbn; congruence. Qed.

Theorem uncertain_group_does_not_retry : retryable Uncertain = false.
Proof. reflexivity. Qed.

(* Physical credit is partitioned before starting. The participating claim
   can pay its own spend but cannot subtract any sibling's debit. *)
Theorem spend_own_claim_preserves_siblings own siblings stage closure following serial :
  own + siblings <= serial -> stage + closure + following + siblings <= serial ->
  siblings <= serial - (stage + closure + following).
Proof. lia. Qed.

Print Assumptions no_appended_bytes_or_lost_prefix_on_refusal.
Print Assumptions acknowledged_group_selects_the_whole_prefix.
Print Assumptions uncertain_group_does_not_retry.
Print Assumptions spend_own_claim_preserves_siblings.

(* Turnover may change the raw frontier, but does not publish an EOF. *)
Definition at_fresh_frontier quoted live := Nat.eqb quoted live.

Theorem moved_frontier_requires_fresh_group_quote before after :
  before <> after -> at_fresh_frontier before after = false.
Proof. apply Nat.eqb_neq. Qed.
Print Assumptions moved_frontier_requires_fresh_group_quote.

(* Same-namespace raw turnover does not publish the requested write. A
   reported advance must move the selected epoch and preserve both high
   waters. A quiet refusal is usable only at the identical frontier. *)
Inductive turnover_report := NoAdvance | ReportsAdvance.
Inductive mounted_retry := KeepOld | Reprepare | Fence.
Record frontier := F { epoch : nat; head : nat; stop : nat;
                       next_birth : nat; next_receipt : nat }.
Definition frontier_eq (a b : frontier) : bool :=
  Nat.eqb (epoch a) (epoch b) && Nat.eqb (head a) (head b) &&
  Nat.eqb (stop a) (stop b) && Nat.eqb (next_birth a) (next_birth b) &&
  Nat.eqb (next_receipt a) (next_receipt b).
Definition classify_turnover report before after same_root :=
  match report with
  | NoAdvance => if frontier_eq before after then KeepOld else Fence
  | ReportsAdvance =>
      if same_root && Nat.ltb (epoch before) (epoch after) &&
           Nat.leb (next_birth before) (next_birth after) &&
           Nat.leb (next_receipt before) (next_receipt after)
      then Reprepare else Fence
  end.

Theorem moved_refusal_fences before after same_root :
  frontier_eq before after = false ->
  classify_turnover NoAdvance before after same_root = Fence.
Proof. cbn. now intros ->. Qed.

Theorem reprepare_requires_same_root_and_fresh_epoch report before after same_root :
  classify_turnover report before after same_root = Reprepare ->
  report = ReportsAdvance /\ same_root = true /\ epoch before < epoch after /\
  next_birth before <= next_birth after /\ next_receipt before <= next_receipt after.
Proof.
  unfold classify_turnover. destruct report.
  - destruct (frontier_eq before after); discriminate.
  - destruct (_ && _ && _ && _) eqn:C; [|discriminate]. intros _.
    repeat rewrite Bool.andb_true_iff in C.
    destruct C as [[[Hr He] Hb] Hc].
    now rewrite Nat.ltb_lt in He; rewrite Nat.leb_le in Hb, Hc.
Qed.

Theorem no_stale_quote_after_raw_advance before after same_root :
  classify_turnover ReportsAdvance before after same_root = Reprepare ->
  frontier_eq before after = false.
Proof.
  intros Adv. apply reprepare_requires_same_root_and_fresh_epoch in Adv.
  destruct Adv as [_ [_ [He _]]].
  unfold frontier_eq.
  destruct (Nat.eqb (epoch before) (epoch after)) eqn:E; [|reflexivity].
  apply Nat.eqb_eq in E. rewrite E in He; lia.
Qed.

Print Assumptions moved_refusal_fences.
Print Assumptions reprepare_requires_same_root_and_fresh_epoch.
Print Assumptions no_stale_quote_after_raw_advance.

(* The cold selected inventory, not the priced retirement projection,
   bounds bytes available before selection. These are geometry bounds,
   independent of alignment and the ordering of device I/O. *)
Definition funded (body control following peer stop ordered : nat) :=
  body + control + following + peer + stop <= ordered.

Theorem separate_recovery_cannot_pay_the_ordinary_quote body control following peer stop ordered reserve :
  ~ funded body control following peer stop ordered ->
  ~ funded body control following peer stop (ordered + reserve - reserve).
Proof. unfold funded; lia. Qed.

Theorem selected_inventory_cannot_borrow_projected_capacity
    current projected body control following peer stop recovery metadata :
  current < body + control + following + peer + stop + recovery + metadata ->
  body + control + following + peer + stop + recovery + metadata <= projected ->
  current < projected /\
  (forall remaining, remaining <= current - recovery - metadata ->
    recovery + metadata <= current ->
    ~ funded body control following peer stop remaining).
Proof.
  unfold funded. intros H P. split; [lia|].
  intros remaining R Enough F. lia.
Qed.

Local Open Scope Z_scope.
Theorem measured_second_cut_capacity :
  8_584_204 < 8_371_200 + 96 + 361_360 + 28_672 /\
  8_371_200 + 96 + 361_360 + 28_672 <= 8_808_958 /\
  8_808_958 < 8_371_200 + 96 + 361_360 + 253_952.
Proof. split; [apply Z.ltb_lt; reflexivity|split; [apply Z.leb_le; reflexivity|apply Z.ltb_lt; reflexivity]]. Qed.

Print Assumptions separate_recovery_cannot_pay_the_ordinary_quote.
Print Assumptions selected_inventory_cannot_borrow_projected_capacity.
Print Assumptions measured_second_cut_capacity.

(* Same-owner post-turnover free bytes are not a write authorization.
   Requote after selection; the root receipt and frontier of the grant must
   match those of the new quote. Neither missing nor overlapping recovery
   capacity may be used as ordinary credit. *)
Close Scope Z_scope.
Definition fresh_group_fits (at_same_cut same_receipt reserve_ready : bool)
    (ordinary body control following peer : nat) : bool :=
  at_same_cut && same_receipt && reserve_ready &&
  Nat.leb (body + control + following + peer) ordinary.

Theorem stale_group_cannot_spend same_receipt reserve_ready ordinary body control following peer :
  fresh_group_fits false same_receipt reserve_ready ordinary body control following peer = false.
Proof. reflexivity. Qed.

Theorem fresh_group_preserves_reserve same_cut same_receipt reserve_ready ordinary body control following peer :
  fresh_group_fits same_cut same_receipt reserve_ready ordinary body control following peer = true ->
  same_cut = true /\ same_receipt = true /\ reserve_ready = true /\
  following + peer <= ordinary - (body + control).
Proof.
  unfold fresh_group_fits; repeat rewrite Bool.andb_true_iff; rewrite Nat.leb_le.
  intros [[[C R] M] F]. repeat split; try assumption; lia.
Qed.

Theorem fresh_group_one_byte_short body control following peer :
  0 < body + control + following + peer ->
  fresh_group_fits true true true (body + control + following + peer - 1) body control following peer = false.
Proof. intros H. cbn. apply Nat.leb_gt; lia. Qed.

Print Assumptions stale_group_cannot_spend.
Print Assumptions fresh_group_preserves_reserve.
Print Assumptions fresh_group_one_byte_short.

(* Two distinct, ready volume flushes may share one successor. A refusal
   precedes staging; it gives no reply and leaves serial preparation available.
   After an attempted publication fails, the caller cannot replay either flush
   against the live owner. Recovery selects one whole Pool root. *)
Inductive ready_pair_outcome := NotGrouped | GroupUncertain | GroupDurable.

Definition select_ready_pair left_live right_live distinct funded
    (attempt : unit -> ready_pair_outcome) :=
  if left_live && right_live && distinct && funded then attempt tt else NotGrouped.

Definition pair_ack outcome :=
  match outcome with GroupDurable => (true, true) | _ => (false, false) end.

Definition pair_live {A : Type} outcome (before after : A * A) :=
  match outcome with GroupDurable => after | _ => before end.

Definition pair_serial_allowed outcome :=
  match outcome with NotGrouped => true | _ => false end.

Theorem ready_pair_requires_both_live_disjoint_funded left right distinct funded attempt :
  select_ready_pair left right distinct funded attempt <> NotGrouped ->
  left = true /\ right = true /\ distinct = true /\ funded = true.
Proof.
  unfold select_ready_pair.
  destruct left, right, distinct, funded; cbn; intuition discriminate.
Qed.

Theorem ready_pair_adopts_both_or_neither A outcome (before after : A * A) :
  (pair_ack outcome = (true, true) /\ pair_live outcome before after = after) \/
  (pair_ack outcome = (false, false) /\ pair_live outcome before after = before).
Proof. destruct outcome; cbn; auto. Qed.

Theorem failed_ready_pair_cannot_retry : pair_serial_allowed GroupUncertain = false.
Proof. reflexivity. Qed.

Theorem pair_spend_protects_outside_claims append root left right outsider capacity :
  append + root <= left + right ->
  left + right + outsider <= capacity ->
  outsider <= capacity - (append + root).
Proof. lia. Qed.

Print Assumptions ready_pair_requires_both_live_disjoint_funded.
Print Assumptions ready_pair_adopts_both_or_neither.
Print Assumptions failed_ready_pair_cannot_retry.
Print Assumptions pair_spend_protects_outside_claims.

(* The cut observer pins one predecessor and admits no other publisher.
   Each selection advances the same counter once. Recovery reads the
   exact selected root, not an arbitrary mix of two per-volume roots. *)
Definition pair_restart {A} (outcome : ready_pair_outcome)
    (before after : A * A) (guard : A) :=
  (pair_live outcome before after, guard).

Theorem cut_after_both_ready_flush_replies A outcome (before after : A * A) (guard : A) :
  pair_ack outcome = (true, true) ->
  pair_restart outcome before after guard = (after, guard).
Proof. destruct outcome; intro Ack; try discriminate Ack; reflexivity. Qed.

Theorem one_selector_advance_excludes_two_publications predecessor selections :
  predecessor + selections = S predecessor -> selections = 1.
Proof. lia. Qed.

Print Assumptions cut_after_both_ready_flush_replies.
Print Assumptions one_selector_advance_excludes_two_publications.

(* The paired volume roots reside in one mirror checkpoint. The existing
   publisher supplies its result only after the ordered roster barrier.
   Admission does not borrow unused credit from the opposite member. *)
Definition mirror_pair_fits spent outsider left_free right_free :=
  (spent + outsider <=? left_free) && (spent + outsider <=? right_free).

Theorem mirror_pair_preserves_each_members_outsider_credit spent outsider left_free right_free :
  mirror_pair_fits spent outsider left_free right_free = true ->
  outsider <= left_free - spent /\ outsider <= right_free - spent.
Proof.
  unfold mirror_pair_fits. rewrite Bool.andb_true_iff, !Nat.leb_le. lia.
Qed.

Definition mirror_pair_attempt (started complete_roster : bool) :=
  if complete_roster then GroupDurable
  else if started then GroupUncertain else NotGrouped.

Theorem incomplete_mirror_pair_never_acknowledges started :
  pair_ack (mirror_pair_attempt started false) = (false, false).
Proof. now destruct started. Qed.

Theorem incomplete_mirror_pair_after_start_cannot_retry :
  pair_serial_allowed (mirror_pair_attempt true false) = false.
Proof. reflexivity. Qed.

Print Assumptions mirror_pair_preserves_each_members_outsider_credit.
Print Assumptions incomplete_mirror_pair_never_acknowledges.
Print Assumptions incomplete_mirror_pair_after_start_cannot_retry.
