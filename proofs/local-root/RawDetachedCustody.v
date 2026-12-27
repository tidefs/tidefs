(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.

(* The Store's selected inventory carries the exclusive sequence ceiling.
   An owner can issue below that ceiling only after the selector settles.
   Cold recovery starts at the selected ceiling, not the last frame found. *)
Theorem recovered_issue_cannot_repeat_old_birth old_birth ceiling new_birth :
  old_birth < ceiling -> ceiling <= new_birth -> old_birth <> new_birth.
Proof. lia. Qed.

Definition disjoint (a_stop b_start b_stop a_start : nat) :=
  a_stop <= b_start \/ b_stop <= a_start.

Theorem held_write_is_outside_successor_replay start stop replay_start replay_end byte :
  disjoint stop replay_start replay_end start ->
  start <= byte < stop -> ~ (replay_start <= byte < replay_end).
Proof. unfold disjoint. intros [H|H]; lia. Qed.

Definition available named predecessor reader provider :=
  negb (named || predecessor || reader || provider).

Theorem only_selected_retirement_and_terminal_custody_permit_reuse n p r w :
  available n p r w = true -> n = false /\ p = false /\ r = false /\ w = false.
Proof. unfold available. rewrite negb_true_iff, !orb_false_iff. tauto. Qed.

Definition exposed selected verified := selected && verified.

Theorem finishing_a_write_is_not_selection verified :
  exposed false verified = false.
Proof. reflexivity. Qed.

Theorem selection_requires_exact_readback selected verified :
  exposed selected verified = true -> selected = true /\ verified = true.
Proof. unfold exposed. now rewrite andb_true_iff. Qed.

(* A selected delta inherits the exact replay window, epoch and next
   ordinary birth. It adds names below the already selected ceiling; it
   does not advance replay over outstanding detached writes. *)
Record span := Span {
  replay_window : nat * nat;
  replay_epoch : nat;
  replay_next : nat;
  names : list (nat * nat)
}.

Definition add_delta old fresh :=
  Span (replay_window old) (replay_epoch old) (replay_next old) (names old ++ fresh).

Theorem delta_leaves_replay_unchanged old fresh :
  replay_window (add_delta old fresh) = replay_window old /\
  replay_epoch (add_delta old fresh) = replay_epoch old /\
  replay_next (add_delta old fresh) = replay_next old.
Proof. repeat split. Qed.

Theorem an_independent_delta_keeps_the_predecessors_exact_names old fresh name :
  In name (names old) -> In name (names (add_delta old fresh)).
Proof. simpl. intros H. apply in_or_app. now left. Qed.

Definition pair_visible terminal body receipt selected :=
  terminal && body && receipt && selected.

Theorem host_pair_requires_both_observations_and_selection t b r s :
  pair_visible t b r s = true -> t = true /\ b = true /\ r = true /\ s = true.
Proof. unfold pair_visible. rewrite !andb_true_iff. tauto. Qed.

(* The provider may execute an independent write during these three
   barriers. The selector ticket stays held through the last observation. *)
Inductive host_turn := Installing | PreparedBarrier | FirstBarrier | SecondBarrier | Joined.

Definition advance turn (terminal_and_exact : bool) :=
  if terminal_and_exact then
    match turn with
    | Installing => PreparedBarrier
    | PreparedBarrier => FirstBarrier
    | FirstBarrier => SecondBarrier
    | SecondBarrier | Joined => Joined
    end
  else turn.

Theorem no_host_reply_from_unjoined_turn turn :
  turn <> Joined -> advance turn false <> Joined.
Proof. simpl. auto. Qed.

Theorem first_selector_observation_is_not_joined :
  advance FirstBarrier true <> Joined.
Proof. discriminate. Qed.

(* The native repair ticket is distinct from a new selection. It copies
   the authenticated winner onto the observed mate, and never repairs the
   replay window, root receipt, or any of the winning dependencies. *)
Definition may_repair_split winner_verified same_copies same_stop same_receipt :=
  winner_verified && same_copies && same_stop && same_receipt.

Theorem changed_split_evidence_refuses winner copies stop receipt :
  may_repair_split winner copies stop receipt = true ->
  winner = true /\ copies = true /\ stop = true /\ receipt = true.
Proof. unfold may_repair_split. rewrite !andb_true_iff. tauto. Qed.

Definition repair_mate {A : Type} (winner : A) := (winner, winner).

Theorem split_repair_does_not_restore_the_losing_choice {A : Type} (winner : A) :
  fst (repair_mate winner) = winner /\ snd (repair_mate winner) = winner.
Proof. split; reflexivity. Qed.

(* The online predecessor check bounds append replay at its captured stop,
   not the independently selected inventory addresses. *)
Definition valid_read limit start len := start + len <= limit.

Theorem detached_range_can_be_verified_after_the_append_stop limit stop first len :
  stop < first -> valid_read limit first len ->
  valid_read limit first len /\ ~ valid_read stop first len.
Proof. unfold valid_read. lia. Qed.

(* Admission charges both recovery work and a selector slot, including
   every unjoined sibling. Foreground can only reserve against an existing
   base; only an explicit maintenance turn can replace that base/window. *)
Record runway := Runway {
  base_epoch : nat;
  append_floor : nat;
  used_slots : nat;
  held_slots : nat;
  used_bytes : nat;
  held_bytes : nat
}.

Definition issue slot_cap byte_cap image r : option runway :=
  if ((used_slots r + held_slots r + 1 <=? slot_cap) &&
      (used_bytes r + held_bytes r + image <=? byte_cap))
  then Some (Runway (base_epoch r) (append_floor r) (used_slots r)
    (S (held_slots r)) (used_bytes r) (held_bytes r + image))
  else None.

Theorem foreground_admission_does_not_replace_base_or_spend_append_floor s b n r next :
  issue s b n r = Some next ->
  base_epoch next = base_epoch r /\ append_floor next = append_floor r.
Proof.
  unfold issue. destruct ((used_slots r + held_slots r + 1 <=? s) &&
    (used_bytes r + held_bytes r + n <=? b)); [intros [= <-]; auto | discriminate].
Qed.

Theorem foreground_admission_honors_both_recovery_budgets s b n r next :
  issue s b n r = Some next ->
  used_slots next + held_slots next <= s /\ used_bytes next + held_bytes next <= b.
Proof.
  unfold issue. destruct ((used_slots r + held_slots r + 1 <=? s) &&
    (used_bytes r + held_bytes r + n <=? b)) eqn:Bound; [|discriminate].
  intros [= <-]. apply andb_true_iff in Bound as [Slots Bytes].
  apply Nat.leb_le in Slots, Bytes. simpl. lia.
Qed.

Definition join image r := Runway (base_epoch r) (append_floor r)
  (S (used_slots r)) (Nat.pred (held_slots r))
  (used_bytes r + image) (held_bytes r - image).

Theorem joining_transfers_not_duplicates_recovery_charge n r :
  0 < held_slots r -> n <= held_bytes r ->
  used_slots (join n r) + held_slots (join n r) = used_slots r + held_slots r /\
  used_bytes (join n r) + held_bytes (join n r) = used_bytes r + held_bytes r.
Proof. unfold join; simpl; lia. Qed.

(* The maintainer deducts only surplus above the live ordinary floor. *)
Definition carve available floor cap := Nat.min (available - floor) cap.

Theorem carve_keeps_the_quoted_append_floor available floor cap :
  floor <= available -> floor <= available - carve available floor cap.
Proof.
  unfold carve. pose proof (Nat.le_min_l (available - floor) cap). lia.
Qed.

Print Assumptions recovered_issue_cannot_repeat_old_birth.
Print Assumptions held_write_is_outside_successor_replay.
Print Assumptions only_selected_retirement_and_terminal_custody_permit_reuse.
Print Assumptions delta_leaves_replay_unchanged.
