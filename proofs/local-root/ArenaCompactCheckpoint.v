(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List NArith.
Import ListNotations.

(* The selected bank contains a checkpoint followed by up to seven
   immutable deltas. A normal edit writes only the next unselected
   slot; a checkpoint writes only the other bank. *)
Definition protected (bank : bool) (n : nat) (slot : bool * nat) :=
  fst slot = bank /\ snd slot <= n.
Definition target (bank : bool) (n : nat) (fold : bool) :=
  if fold then (negb bank, 0) else (bank, S n).

Theorem prepare_does_not_replace_selected_prefix bank n fold :
  ~ protected bank n (target bank n fold).
Proof. unfold protected, target. destruct fold, bank; simpl; intros [E H]; try discriminate; lia. Qed.

Theorem full_window_forces_checkpoint bank n fold :
  n <= 7 -> fold = Nat.eqb n 7 -> snd (target bank n fold) <= 7.
Proof.
  intros H ->. unfold target. destruct (Nat.eqb n 7) eqn:E; simpl; try lia.
  apply Nat.eqb_neq in E. lia.
Qed.

(* Tokens denote exact digests, not generation numbers or partial bytes.
   Replay walks the authoritative prefix; it may not skip a broken link. *)
Fixpoint replay (head : nat) (rows : list (nat * nat)) : option nat :=
  match rows with
  | [] => Some head
  | (before, after) :: tail =>
    if head =? before then replay after tail else None
  end.

Theorem replay_preserves_order a prefix b suffix :
  replay a prefix = Some b -> replay a (prefix ++ suffix) = replay b suffix.
Proof.
  revert a. induction prefix as [| [before after] prefix IH]; simpl; intros a H.
  - now inversion H.
  - destruct (a =? before); try discriminate. now apply IH.
Qed.

Theorem a_recycled_link_cannot_extend_the_wrong_attempt a b c tail :
  a <> b -> replay a ((b, c) :: tail) = None.
Proof. intros H. simpl. apply Nat.eqb_neq in H. now rewrite H. Qed.

Inductive Reopen := Old | New | Refuse.
Definition reopen (normal checkpoint deltas final_dependencies : bool) :=
  if normal then
    if checkpoint && deltas && final_dependencies then New else Refuse
  else Old.

(* Normal authority is chosen independently of closure verification.
   Under the current two barriers, no valid normal may advance before
   the entire closure was prepared. Later loss refuses; it cannot roll
   back to a checkpoint. This does not model authentication itself. *)
Theorem selected_log_damage_is_not_rollback c d b :
  reopen true c d b <> Old.
Proof. unfold reopen. destruct (c && d && b); discriminate. Qed.

Theorem surviving_normal_and_prepared_closure_are_sufficient :
  reopen true true true true = New.
Proof. reflexivity. Qed.

Theorem witness_only_does_not_advance_the_normal_choice c d b :
  reopen false c d b = Old.
Proof. reflexivity. Qed.

(* With exact copies or erasures, no normal can name a pre-acknowledged
   generation after the selecting barrier. The next preparation may
   replace the witness, but may not write an older generation. *)
Definition floor (ack : nat) (evidence : option nat) :=
  match evidence with None => True | Some g => ack <= g end.
Definition choose_copy a b witness :=
  match a, b with
  | Some x, Some y => Some (Nat.max x y)
  | Some x, None | None, Some x => Some x
  | None, None => witness
  end.

Theorem authenticated_copy_choice_keeps_ack_floor ack a b witness :
  floor ack a -> floor ack b -> floor ack witness ->
  floor ack (choose_copy a b witness).
Proof.
  destruct a as [x |], b as [y |]; simpl; intros A B W.
  - eapply Nat.le_trans. exact A. apply Nat.le_max_l.
  - exact A.
  - exact B.
  - exact W.
Qed.

(* Switching banks while building the fourth checkpoint page would let
   authority move ahead of its closure. The selected prefix is safe only
   when staging preserves it and closure checks follow selector choice. *)
Theorem partial_checkpoint_is_not_served c d :
  reopen true false c d = Refuse.
Proof. reflexivity. Qed.

(* A death record is not by itself permission to overwrite the grain.
   Preserve the old view until the selecting turn is durable and collected. *)
Definition reusable selected collected live retained pinned delegated :=
  selected && collected && negb (live || retained || pinned || delegated).

Theorem no_reuse_before_collection s l r p d : reusable s false l r p d = false.
Proof. unfold reusable. now destruct s. Qed.

Theorem reuse_excludes_every_hold s c l r p d :
  reusable s c l r p d = true -> l = false /\ r = false /\ p = false /\ d = false.
Proof. unfold reusable. destruct s, c, l, r, p, d; simpl; intros E; try discriminate; auto. Qed.

Print Assumptions prepare_does_not_replace_selected_prefix.
Print Assumptions full_window_forces_checkpoint.
Print Assumptions replay_preserves_order.
Print Assumptions a_recycled_link_cannot_extend_the_wrong_attempt.
Print Assumptions selected_log_damage_is_not_rollback.
Print Assumptions surviving_normal_and_prepared_closure_are_sufficient.
Print Assumptions witness_only_does_not_advance_the_normal_choice.
Print Assumptions authenticated_copy_choice_keeps_ack_floor.
Print Assumptions partial_checkpoint_is_not_served.
Print Assumptions no_reuse_before_collection.
Print Assumptions reuse_excludes_every_hold.

(* One page per append, with the eighth edit included in a four-page
   checkpoint. Count the synchronous fold, not only the cheap turns. *)
Definition delta_pages := 1.
Definition checkpoint_pages := 4.
Definition edits_per_bank := 8.
Definition reserved_pages := 2 * (checkpoint_pages + edits_per_bank - 1).

Theorem complete_cycle_writes_eleven_pages :
  (edits_per_bank - 1) * delta_pages + checkpoint_pages = 11.
Proof. reflexivity. Qed.

Theorem replay_storage_and_scan_have_distinct_bounds :
  reserved_pages = 22 /\ checkpoint_pages + edits_per_bank - 1 = 11.
Proof. split; reflexivity. Qed.

(* The small fixture's checkpoint has a dense 48-byte allocation row
   per physical grain, three 88-byte live mappings and two inode rows.
   Allow 128 envelope bytes per page and 512 further header bytes. *)
Theorem packed_checkpoint_fits :
  (256 * 48 + 3 * 88 + 2 * 104 + 512 <= 4 * (4096 - 128))%N.
Proof. apply N.leb_le. reflexivity. Qed.

Print Assumptions complete_cycle_writes_eleven_pages.
Print Assumptions replay_storage_and_scan_have_distinct_bounds.
Print Assumptions packed_checkpoint_fits.

(* The stale-record replacement and the final handoff guard both take the
   exact record exclusively. Abandoning a reply does not clear providers. *)
Definition takeover_target eligible exact (holders : nat) bank (_cancelled : bool) :=
  if eligible && exact && (holders =? 0) then Some (target bank 0 true) else None.

Theorem outstanding_provider_forbids_checkpoint_handoff eligible exact bank cancelled n :
  takeover_target eligible exact (S n) bank cancelled = None.
Proof. unfold takeover_target. simpl. now rewrite andb_false_r. Qed.

Theorem checkpoint_handoff_uses_other_bank eligible exact n bank cancelled next :
  takeover_target eligible exact n bank cancelled = Some next ->
  eligible = true /\ exact = true /\ n = 0 /\ fst next = negb bank /\ snd next = 0.
Proof.
  unfold takeover_target. destruct eligible, exact; simpl; try discriminate.
  destruct (n =? 0) eqn:E; try discriminate. apply Nat.eqb_eq in E.
  intros H. inversion H. auto.
Qed.

Print Assumptions outstanding_provider_forbids_checkpoint_handoff.
Print Assumptions checkpoint_handoff_uses_other_bank.

(* The adapter charges a slot from admission to reply. Cold selection
   does not authorize returned bytes: the shared lane must verify again. *)
Definition mounted_read accepted exact_handle terminal verified :=
  accepted && exact_handle && terminal && verified.

Theorem mounted_read_requires_exact_verified_completion a h t v :
  mounted_read a h t v = true -> a = true /\ h = true /\ t = true /\ v = true.
Proof. unfold mounted_read. now rewrite !andb_true_iff; tauto. Qed.

Theorem no_reply_data_after_unchecked_or_missing_terminal a h t v :
  t = false \/ v = false -> mounted_read a h t v = false.
Proof. unfold mounted_read. destruct a, h, t, v; simpl; intuition discriminate. Qed.

Print Assumptions mounted_read_requires_exact_verified_completion.
Print Assumptions no_reply_data_after_unchecked_or_missing_terminal.

(* One flight owns the writable reservation. A terminal receipt permits
   preparation, not a FUSE reply. Only selected and collected work replies. *)
Inductive WritePhase := Posted | BodyDone | Selected | Collected | Uncertain.
Definition may_reply_write p := match p with Collected => true | _ => false end.
Definition may_place free_before reclaim_now := free_before && negb reclaim_now.

Theorem no_reply_for_body_or_uncertain :
  may_reply_write BodyDone = false /\ may_reply_write Uncertain = false.
Proof. split; reflexivity. Qed.

Theorem selection_without_collection_is_not_reply : may_reply_write Selected = false.
Proof. reflexivity. Qed.

Theorem a_new_placement_cannot_spend_the_same_edits_retirement free_before :
  may_place free_before true = false.
Proof. now destruct free_before. Qed.

Print Assumptions no_reply_for_body_or_uncertain.
Print Assumptions selection_without_collection_is_not_reply.
Print Assumptions a_new_placement_cannot_spend_the_same_edits_retirement.

(* One host receipt covers both reserved births. The prepare callback must
   verify both bodies before either normal selector is issued. *)
Definition pair_can_select (terminal metadata left right : bool) :=
  terminal && metadata && left && right.

Theorem no_pair_selection_if_either_body_fails terminal metadata l r :
  l = false \/ r = false -> pair_can_select terminal metadata l r = false.
Proof. unfold pair_can_select. destruct terminal, metadata, l, r; simpl; intuition discriminate. Qed.

Theorem pair_selection_requires_one_terminal_and_both_bodies t m l r :
  pair_can_select t m l r = true -> t = true /\ m = true /\ l = true /\ r = true.
Proof. unfold pair_can_select. now rewrite !andb_true_iff; tauto. Qed.

Print Assumptions no_pair_selection_if_either_body_fails.
Print Assumptions pair_selection_requires_one_terminal_and_both_bodies.

(* Each admission consumes its bodies' serials and one root serial from
   one frontier. Skipping a pre-I/O refusal leaves a harmless gap. *)
Definition reserved_root (frontier width : nat) := frontier + width + 1.

Theorem next_flight_starts_after_predecessor_root frontier width :
  frontier < reserved_root frontier width /\
  reserved_root frontier width < S (reserved_root frontier width).
Proof. unfold reserved_root. lia. Qed.

Definition may_issue_head fenced publisher_idle (flights : list (nat * bool)) :=
  if fenced || negb publisher_idle then None else
  match flights with (id, true) :: _ => Some id | _ => None end.

Theorem ready_tail_does_not_overtake fenced idle head tail rest :
  may_issue_head fenced idle ((head, false) :: (tail, true) :: rest) = None.
Proof. unfold may_issue_head. now destruct (fenced || negb idle). Qed.

Theorem only_idle_unfenced_head_may_issue fenced idle flights id :
  may_issue_head fenced idle flights = Some id ->
  fenced = false /\ idle = true /\ exists rest, flights = (id, true) :: rest.
Proof.
  unfold may_issue_head. destruct fenced, idle; simpl; try discriminate.
  destruct flights as [|[head ready] rest]; try discriminate.
  destruct ready; try discriminate. intros H. inversion H. eauto.
Qed.

Definition free_for_next (reserved : list nat) grain :=
  negb (existsb (Nat.eqb grain) reserved).

Theorem pending_body_grain_is_not_a_free_destination reserved grain :
  In grain reserved -> free_for_next reserved grain = false.
Proof.
  intros H. unfold free_for_next. assert (existsb (Nat.eqb grain) reserved = true) as E.
  { apply existsb_exists. exists grain. now rewrite Nat.eqb_refl. }
  now rewrite E.
Qed.

Print Assumptions next_flight_starts_after_predecessor_root.
Print Assumptions ready_tail_does_not_overtake.
Print Assumptions only_idle_unfenced_head_may_issue.
Print Assumptions pending_body_grain_is_not_a_free_destination.

(* One host READ limit counts every Pool. Owning a free local slot does
   not authorize work while the sum of charged grains fills the host. *)
Definition admit_single_read host per_pool own other :=
  (own + other <? host) && (own <? per_pool).

Theorem full_read_host_refuses_despite_local_credit host cap own other :
  host <= own + other -> admit_single_read host cap own other = false.
Proof.
  intros H. unfold admit_single_read. apply Nat.ltb_ge in H. now rewrite H.
Qed.

Theorem release_other_read_restores_credit host cap own other :
  own + S other = host -> own < cap ->
  admit_single_read host cap own (S other) = false /\
  admit_single_read host cap own other = true.
Proof.
  intros H L. split.
  - apply full_read_host_refuses_despite_local_credit. lia.
  - unfold admit_single_read. apply andb_true_iff. split; apply Nat.ltb_lt; lia.
Qed.

Print Assumptions full_read_host_refuses_despite_local_credit.
Print Assumptions release_other_read_restores_credit.

(* The retained transcript contains exactly the pages in the selected
   closure. Exact equality reuses the authenticated parser result; any
   change in a covered page prevents reusing that result. *)
Section ExactReadback.
Context {Page View : Type}.
Variable equal_page : Page -> Page -> bool.
Hypothesis equality_exact : forall a b, equal_page a b = true <-> a = b.

Fixpoint exact_pages (expected actual : list Page) : bool :=
  match expected, actual with
  | [], [] => true
  | a :: xs, b :: ys => equal_page a b && exact_pages xs ys
  | _, _ => false
  end.

Theorem exact_pages_sound expected actual :
  exact_pages expected actual = true <-> expected = actual.
Proof.
  revert actual. induction expected as [|a xs IH]; intros [|b ys]; simpl;
    try (split; congruence).
  rewrite andb_true_iff, equality_exact, IH. intuition congruence.
Qed.

Theorem equal_readback_reuses_exact_parser (decode : list Page -> option View)
    expected actual view :
  decode expected = Some view -> exact_pages expected actual = true ->
  decode actual = Some view.
Proof. intros H E. apply exact_pages_sound in E. congruence. Qed.
End ExactReadback.

Print Assumptions exact_pages_sound.
Print Assumptions equal_readback_reuses_exact_parser.

(* The fused fold passes the actual result of the checked edit directly
   to the serializer. The check is pure and scoped to the same state and
   choice. This says nothing about readback or publication. *)
Section CheckedFold.
Context {State Pages : Type}.
Variable apply_edit : State -> option State.
Variable valid : State -> bool.
Variable encode : State -> option Pages.
Hypothesis checked_edit : forall base next,
  apply_edit base = Some next -> valid next = true.

Definition twice base :=
  match apply_edit base with
  | Some next => if valid next then encode next else None
  | None => None
  end.

Definition once base :=
  match apply_edit base with
  | Some next => encode next
  | None => None
  end.

Theorem same_fold_with_one_validation base : once base = twice base.
Proof.
  unfold once, twice. destruct (apply_edit base) as [next|] eqn:H; auto.
  now rewrite (checked_edit base next H).
Qed.
End CheckedFold.

Print Assumptions same_fold_with_one_validation.
