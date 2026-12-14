(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The caller supplies authenticated closures and terminal custody evidence.
   These obligations do not establish that a parser, disk, or provider meets
   those premises. Allocation remains disabled during repair, so no complete
   census of rejected choices is needed to write the fixed selector copies. *)
Record authority := Authority {
  epoch : nat;
  copies_converged : bool;
  selected_verified : bool;
  old_provider_fenced : bool
}.
Definition may_issue current prior_epoch :=
  copies_converged current && selected_verified current &&
  old_provider_fenced current && (prior_epoch <? epoch current).

Theorem issue_requires_new_epoch_and_repaired_copies state prior_epoch :
  may_issue state prior_epoch = true ->
  copies_converged state = true /\ selected_verified state = true /\
  old_provider_fenced state = true /\ prior_epoch < epoch state.
Proof. unfold may_issue. rewrite !andb_true_iff, Nat.ltb_lt. intuition. Qed.

Section Arena.
  Variable selected retained pins custody : list nat.
  Definition cold_unavailable := selected ++ retained ++ pins ++ custody.
  Definition live_unavailable (deferred : list nat) := cold_unavailable ++ deferred.
  Definition is_free blocked slot := negb (existsb (Nat.eqb slot) blocked).

  Lemma is_free_iff blocked slot : is_free blocked slot = true <-> ~ In slot blocked.
  Proof.
    unfold is_free. rewrite negb_true_iff. split.
    - intros H I. assert (existsb (Nat.eqb slot) blocked = true) as E.
      { apply existsb_exists. exists slot. now rewrite Nat.eqb_refl. }
      congruence.
    - intros H. destruct (existsb (Nat.eqb slot) blocked) eqn:E; [|reflexivity].
      apply existsb_exists in E as [other [I Q]]. apply Nat.eqb_eq in Q. subst other.
      contradiction.
  Qed.

  Theorem deferred_release_does_not_make_retained_slots_free deferred slot :
    In slot retained -> is_free (live_unavailable deferred) slot = false.
  Proof.
    intros I. destruct (is_free _ _) eqn:E; [|reflexivity].
    apply is_free_iff in E. exfalso. apply E.
    unfold live_unavailable, cold_unavailable. repeat rewrite in_app_iff. auto.
  Qed.

  Theorem cold_may_recover_abandoned_work_only_outside_live_closure deferred slot :
    is_free (cold_unavailable ++ deferred) slot = false ->
    is_free cold_unavailable slot = true -> In slot deferred.
  Proof.
    intros Blocked Free. apply is_free_iff in Free.
    unfold is_free in Blocked. apply negb_false_iff in Blocked.
    apply existsb_exists in Blocked as [other [I Q]]. apply Nat.eqb_eq in Q. subst other.
    apply in_app_iff in I. tauto.
  Qed.
End Arena.

(* An exact birth is the pair (epoch, allocation sequence), not the slot. *)
Theorem earlier_epoch_cannot_match_new_allocation (old new seq_old seq_new : nat) :
  old < new -> (old, seq_old) <> (new, seq_new).
Proof. intros Order Equal. inversion Equal. lia. Qed.

(* Selection and verification are separate: an unreadable winner is not
   evidence that the earlier publication should be served instead. *)
Definition recover (chosen : option nat) (verified : bool) : option nat :=
  match chosen with
  | Some root => if verified then Some root else None
  | None => None
  end.

Theorem unverified_winner_cannot_fall_back winner :
  recover (Some winner) false = None.
Proof. reflexivity. Qed.

Definition grants_fit current pending incoming limit :=
  current + pending + incoming <=? limit.

Theorem selecting_one_grant_preserves_retirement_limit current pending incoming actual limit :
  grants_fit current pending incoming limit = true -> actual <= incoming ->
  current + actual + pending <= limit.
Proof. unfold grants_fit. rewrite Nat.leb_le. lia. Qed.

(* The owner tracks a read by its ticket and full allocation birth, not by
   grain alone. The terminal-pending state still carries a physical pin;
   a delivered buffer instead holds only the charge for resident bytes. *)
Record grain_birth := GrainBirth { grain : nat; writer_epoch : nat; serial : nat }.
Record read_ticket := ReadTicket { import_owner : nat; read_serial : nat }.
Definition ticket_eq x y := (import_owner x =? import_owner y) && (read_serial x =? read_serial y).
Definition birth_eq x y := (grain x =? grain y) && (writer_epoch x =? writer_epoch y) && (serial x =? serial y).

Lemma exact_read_birth x y : birth_eq x y = true <-> x = y.
Proof.
  destruct x, y. unfold birth_eq; simpl. rewrite !andb_true_iff, !Nat.eqb_eq.
  split; [intros [[-> ->] ->] | intros [= -> -> ->]]; auto.
Qed.

Inductive read_slot := Empty | Reading (t : read_ticket) (b : grain_birth)
  | Complete (t : read_ticket) (b : grain_birth) | ReplyBuffer.
Definition pinned (b : grain_birth) (r : read_slot) :=
  match r with Reading _ x | Complete _ x => birth_eq b x | _ => false end.
Definition charged r := match r with Empty => false | _ => true end.
Definition collect_read r message current dirty :=
  match r with
  | Complete t b => if ticket_eq message t
                    then if birth_eq b current && negb dirty then (ReplyBuffer, true) else (Empty, false)
                    else (r, false)
  | _ => (r, false)
  end.

Theorem uncollected_ended_read_still_blocks_retirement t b : pinned b (Complete t b) = true.
Proof. simpl. now apply exact_read_birth. Qed.

Theorem a_read_does_not_pin_another_birth t a b : a <> b -> pinned a (Complete t b) = false.
Proof. intros Different. simpl. destruct (birth_eq a b) eqn:E; [|reflexivity]. now apply exact_read_birth in E. Qed.

Theorem stale_completion_neither_releases_pin_nor_replies t x b current dirty :
  t <> x -> collect_read (Complete t b) x current dirty = (Complete t b, false).
Proof.
  intros Different. simpl. unfold ticket_eq. destruct t, x. simpl in *.
  destruct (_ && _) eqn:E; [|reflexivity].
  rewrite andb_true_iff, !Nat.eqb_eq in E. destruct E as [-> ->]. contradiction.
Qed.

Theorem delivered_read_keeps_buffer_credit t x b current dirty next :
  collect_read (Complete t b) x current dirty = (next, true) ->
  b = current /\ dirty = false /\ pinned b next = false /\ charged next = true.
Proof.
  simpl. destruct (ticket_eq _ _); [|discriminate].
  destruct (birth_eq _ _ && negb _) eqn:E; [|discriminate].
  intros [= <-]. rewrite andb_true_iff, exact_read_birth, negb_true_iff in E. simpl. intuition.
Qed.

Print Assumptions issue_requires_new_epoch_and_repaired_copies.
Print Assumptions deferred_release_does_not_make_retained_slots_free.
Print Assumptions cold_may_recover_abandoned_work_only_outside_live_closure.
Print Assumptions earlier_epoch_cannot_match_new_allocation.
Print Assumptions unverified_winner_cannot_fall_back.
Print Assumptions selecting_one_grant_preserves_retirement_limit.
Print Assumptions uncollected_ended_read_still_blocks_retirement.
Print Assumptions a_read_does_not_pin_another_birth.
Print Assumptions stale_completion_neither_releases_pin_nor_replies.
Print Assumptions delivered_read_keeps_buffer_credit.

(* The owner hands the publisher a complete interval of metadata sequence
   numbers before a disjoint data reservation may use the remaining suffix. *)
Definition funded_serial first count candidate := first <= candidate < first + count.

Theorem publication_and_later_placement_have_distinct_births epoch first count metadata data :
  funded_serial first count metadata -> first + count <= data ->
  (epoch : nat, metadata) <> (epoch, data).
Proof. unfold funded_serial. intros Bounds Later Same. inversion Same. lia. Qed.

(* The prior collected mapping remains the read authority except for an
   affected mapping. The slot is not released by running the publisher. *)
Inductive publication_phase := Idle | Publishing | Lost.
Definition may_start phase :=
  match phase with Idle => true | _ => false end.
Definition available_after_collection phase (retired : nat) (verified : bool) :=
  match phase with Publishing => if verified then Some retired else None | _ => None end.
Definition reply_during_publication pending_mapping requested :=
  negb (pending_mapping =? requested).

Theorem in_flight_publisher_cannot_start_another_or_release_without_verification grain :
  may_start Publishing = false /\ available_after_collection Publishing grain false = None.
Proof. split; reflexivity. Qed.

Theorem pending_mapping_cannot_read_predecessor mapping :
  reply_during_publication mapping mapping = false.
Proof. unfold reply_during_publication. now rewrite Nat.eqb_refl. Qed.

(* The overwrite consumes a selected-free destination. Folding one eligible
   retirement adds two point edits but spends neither the drain floor nor a
   concurrent grant. Its reclaimed grain is a result, never an input. *)
Theorem folded_overwrite_preserves_drain_credit slots grants :
  64 * (S grants) + 20 <= slots -> 64 * grants + 20 <= slots - (7 * 9 + 1).
Proof. lia. Qed.

Theorem folded_grain_is_not_a_placement_input (available : list nat) destination retired :
  In destination available -> ~ In retired available -> destination <> retired.
Proof. intros Present Absent Same. subst destination. contradiction. Qed.

Print Assumptions folded_overwrite_preserves_drain_credit.
Print Assumptions folded_grain_is_not_a_placement_input.

(* Retirement rows and free grains are separate admission currencies. A
   verified fold consumes one retired row while adding its successor. At
   row pressure it preserves the budget for both placement slots. *)
Definition fold_for_pressure free retired slots limit :=
  (free <? slots) || (limit <=? retired + slots).

Theorem row_pressure_triggers_even_with_free_grains free retired slots limit :
  limit <= retired + slots -> fold_for_pressure free retired slots limit = true.
Proof. intros Pressure. unfold fold_for_pressure. apply Nat.leb_le in Pressure.
  now rewrite Pressure, orb_true_r. Qed.

Theorem eligible_fold_preserves_two_grant_rows free retired limit :
  0 < retired -> retired + 2 <= limit ->
  let after := if fold_for_pressure free retired 2 limit then S retired - 1 else S retired in
  after + 2 <= limit.
Proof. intros Nonempty Bounded. unfold fold_for_pressure.
  destruct (free <? 2), (limit <=? retired + 2) eqn:Rows; cbn; try lia.
  apply Nat.leb_gt in Rows. lia. Qed.

Print Assumptions row_pressure_triggers_even_with_free_grains.
Print Assumptions eligible_fold_preserves_two_grant_rows.

(* One inode and root, four edits for each replacement, two further
   edits per independently eligible fold. Both placements are funded
   together; the folds do not supply their destinations. *)
Theorem pair_preserves_control_floor free_pages folds :
  2 * 64 + 20 <= free_pages -> folds <= 2 ->
  20 <= free_pages - ((1 + 2 * 4 + 2 * folds) * 9 + 1).
Proof. lia. Qed.

Theorem pair_retirement_is_bounded retired folds limit :
  retired + 2 <= limit -> folds <= retired -> retired - folds + 2 <= limit.
Proof. lia. Qed.

Definition pair_selected normal left_verified right_verified :=
  normal && left_verified && right_verified.

Theorem pair_cannot_select_when_second_fails normal left_verified :
  pair_selected normal left_verified false = false.
Proof. unfold pair_selected. now rewrite andb_false_r. Qed.

Print Assumptions pair_preserves_control_floor.
Print Assumptions pair_retirement_is_bounded.
Print Assumptions pair_cannot_select_when_second_fails.

(* One host job can carry two grains. The fixed extra grain is a byte
   credit, not a worker. Charge and release are in the same dispatcher. *)
Definition whole_host_fits jobs grains limit :=
  (jobs <? limit) && (grains + 2 <=? limit + 1).

Theorem one_free_worker_can_take_a_pair jobs grains limit :
  jobs < limit -> grains = jobs -> whole_host_fits jobs grains limit = true.
Proof.
  intros Jobs Grains. unfold whole_host_fits. apply andb_true_intro. split.
  - now apply Nat.ltb_lt.
  - apply Nat.leb_le. lia.
Qed.

Theorem whole_host_charge_is_bounded jobs grains limit :
  whole_host_fits jobs grains limit = true -> jobs + 1 <= limit /\ grains + 2 <= limit + 1.
Proof.
  unfold whole_host_fits. intros H. apply andb_true_iff in H as [Jobs Grains].
  apply Nat.ltb_lt in Jobs. apply Nat.leb_le in Grains. lia.
Qed.

Print Assumptions one_free_worker_can_take_a_pair.
Print Assumptions whole_host_charge_is_bounded.
