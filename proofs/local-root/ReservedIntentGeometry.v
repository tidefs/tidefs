(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lia.

(* The member header binds one fixed tail reservation. The Store's ordinary
   admission checks the entire extent, including any terminal bytes. The old
   decoder checks only its exact supported version and can never select v3. *)
Definition interval lo hi p := lo <= p < hi.
Definition ordinary_write data_start arena_start offset bytes terminal :=
  data_start <= offset /\ offset + bytes + terminal <= arena_start.
Definition arena_member (geometry_end backup_label_start : nat) :=
  geometry_end = backup_label_start.

Theorem ordinary_admission_cannot_touch_intent data_start arena_start arena_end offset bytes terminal p :
  ordinary_write data_start arena_start offset bytes terminal ->
  interval offset (offset + bytes + terminal) p ->
  ~ interval arena_start arena_end p.
Proof. unfold ordinary_write, interval. lia. Qed.

Theorem intent_and_backup_label_do_not_overlap arena_start arena_end backup_label_start member_end p :
  arena_member arena_end backup_label_start ->
  interval arena_start arena_end p -> ~ interval backup_label_start member_end p.
Proof. unfold arena_member, interval. lia. Qed.

Theorem changed_capacity_cannot_relocate_the_arena arena_end old_label new_label :
  arena_member arena_end old_label -> new_label <> old_label ->
  ~ arena_member arena_end new_label.
Proof. unfold arena_member. congruence. Qed.

Definition v2_accepts version := version =? 2.
Theorem old_member_decoder_refuses_reserved_geometry : v2_accepts 3 = false.
Proof. reflexivity. Qed.

Print Assumptions ordinary_admission_cannot_touch_intent.
Print Assumptions intent_and_backup_label_do_not_overlap.
Print Assumptions changed_capacity_cannot_relocate_the_arena.

(* This is an admission model, not an ordering or device-atomicity model.
   [agrees] includes verified label seals, identities, and fixed geometry. *)
Definition accepts_reserved mounted v3 primary backup agrees :=
  mounted && v3 && primary && backup && agrees.

Theorem no_incomplete_reserved_mount mounted v3 primary backup agrees :
  accepts_reserved mounted v3 primary backup agrees = true ->
  mounted = true /\ v3 = true /\ primary = true /\ backup = true /\ agrees = true.
Proof. destruct mounted, v3, primary, backup, agrees; simpl; intuition congruence. Qed.

Print Assumptions no_incomplete_reserved_mount.

(* The selected root records a dataset ID and its immutable birth. A
   binding grants only the admitted relative interval; it has no writer. *)
Definition exact_binding (dataset birth stored_dataset stored_birth : nat) :=
  dataset = stored_dataset /\ birth = stored_birth.

Theorem same_id_different_birth_has_no_binding dataset old_birth new_birth :
  old_birth <> new_birth -> ~ exact_binding dataset new_birth dataset old_birth.
Proof. unfold exact_binding. intuition congruence. Qed.

Theorem selected_adjacent_intent_ranges_do_not_overlap a a_len b b_len p :
  a + a_len <= b -> interval a (a + a_len) p -> ~ interval b (b + b_len) p.
Proof. unfold interval. lia. Qed.

Print Assumptions same_id_different_birth_has_no_binding.
Print Assumptions selected_adjacent_intent_ranges_do_not_overlap.

(* Translate a checked request inside a selected relative extent. *)
Theorem positioned_extent_stays_in_arena arena extent length offset bytes p :
  extent + length <= arena -> offset + bytes <= length ->
  interval (extent + offset) (extent + offset + bytes) p ->
  p < arena.
Proof. unfold interval. lia. Qed.

Theorem positioned_extent_cannot_write_adjacent_extent left length right offset bytes p :
  left + length <= right -> offset + bytes <= length ->
  interval (left + offset) (left + offset + bytes) p ->
  p < right.
Proof. eapply positioned_extent_stays_in_arena. Qed.

Print Assumptions positioned_extent_stays_in_arena.
Print Assumptions positioned_extent_cannot_write_adjacent_extent.

(* The carrier persists a record before starting head selection. The
   recovery relation refuses an invalid election rather than guessing. *)
Inductive intent_cut := BeforeRecord | AfterRecord | InvalidHead | AfterHead.
Definition visible_prefix (old : nat) (cut : intent_cut) : option nat :=
  match cut with
  | BeforeRecord | AfterRecord => Some old
  | InvalidHead => None
  | AfterHead => Some (S old)
  end.
Definition persisted_prefix (old : nat) (cut : intent_cut) : nat :=
  match cut with BeforeRecord => old | _ => S old end.

Theorem no_selected_prefix_reaches_unpersisted_record old cut seen :
  visible_prefix old cut = Some seen -> seen <= persisted_prefix old cut.
Proof. destruct cut; simpl; intros E; try discriminate; inversion E; lia. Qed.

Theorem prepared_tail_does_not_advance_selection old :
  visible_prefix old AfterRecord = Some old.
Proof. reflexivity. Qed.

Print Assumptions no_selected_prefix_reaches_unpersisted_record.
Print Assumptions prepared_tail_does_not_advance_selection.

(* Only the verified snapshot is shared with a consumer. The booleans
   abstract head validation and complete prefix verification. *)
Definition intent_snapshot (heads complete : bool) (sectors budget : nat) : option nat :=
  if heads && complete && (sectors <=? budget) then Some sectors else None.

Theorem no_partial_intent_snapshot heads complete sectors budget delivered :
  intent_snapshot heads complete sectors budget = Some delivered ->
  heads = true /\ complete = true /\ delivered = sectors /\ delivered <= budget.
Proof.
  unfold intent_snapshot.
  destruct heads, complete; simpl; try discriminate.
  destruct (sectors <=? budget) eqn:B; try discriminate.
  intros E. inversion E; subst. apply Nat.leb_le in B. repeat split; assumption || reflexivity.
Qed.

Print Assumptions no_partial_intent_snapshot.

(* Coverage is part of the selected root, not a second authority. A
   prepared rename can change neither namespace nor coverage on its own. *)
Definition rename_selection (old_root new_root old_cut : nat) (selected : bool) :=
  if selected then (new_root, S old_cut) else (old_root, old_cut).

Theorem unselected_rename_keeps_prior_root_and_cut old_root new_root old_cut :
  rename_selection old_root new_root old_cut false = (old_root, old_cut).
Proof. reflexivity. Qed.

Theorem selected_rename_is_not_replayed_twice old_root new_root old_cut :
  let (_, persisted_cut) := rename_selection old_root new_root old_cut true in
  ~ persisted_cut < S old_cut.
Proof. simpl. lia. Qed.

Print Assumptions unselected_rename_keeps_prior_root_and_cut.
Print Assumptions selected_rename_is_not_replayed_twice.

(* The selected root and the authenticated head are independent inputs to
   replay. Restoring an older, otherwise valid head cannot lower coverage. *)
Definition classify_rename_replay (covered head : nat) : option bool :=
  if head <? covered then None
  else if head =? covered then Some false
  else if head =? S covered then Some true
  else None.

Theorem rolled_back_rename_head_refused covered head :
  head < covered -> classify_rename_replay covered head = None.
Proof. intros H. apply Nat.ltb_lt in H. unfold classify_rename_replay. now rewrite H. Qed.

Theorem same_head_retries_only_before_selection old_root new_root old_cut selected :
  classify_rename_replay (snd (rename_selection old_root new_root old_cut selected)) (S old_cut)
    = Some (negb selected).
Proof.
  destruct selected; cbn [rename_selection snd negb]; unfold classify_rename_replay.
  - now rewrite Nat.ltb_irrefl, Nat.eqb_refl.
  - assert (L : (S old_cut <? old_cut) = false) by (apply Nat.ltb_ge; lia).
    assert (E : (S old_cut =? old_cut) = false) by (apply Nat.eqb_neq; lia).
    now rewrite L, E, Nat.eqb_refl.
Qed.

Print Assumptions rolled_back_rename_head_refused.
Print Assumptions same_head_retries_only_before_selection.

(* The media checks abstract the verified heads and exact prefix/coverage
   witness, or the pre-genesis check for an inactive reservation. *)
Definition mount_log_admitted (active valid : bool) (covered head : nat) : bool :=
  valid && (negb active || (head =? covered)).

Theorem active_log_mount_requires_exact_coverage valid covered head :
  mount_log_admitted true valid covered head = true -> valid = true /\ head = covered.
Proof. unfold mount_log_admitted. simpl. rewrite Bool.andb_true_iff, Nat.eqb_eq. auto. Qed.

Theorem inactive_reservation_requires_compatible_genesis valid covered head :
  mount_log_admitted false valid covered head = valid.
Proof. destruct valid; reflexivity. Qed.

Print Assumptions active_log_mount_requires_exact_coverage.
Print Assumptions inactive_reservation_requires_compatible_genesis.

Definition fresh_heads_writable (active first second : bool) :=
  negb active && first && second.

Theorem no_reinitialization_of_active_extent first second :
  fresh_heads_writable true first second = false.
Proof. reflexivity. Qed.

Theorem initialization_needs_both_checked_slots active first second :
  fresh_heads_writable active first second = true -> first = true /\ second = true.
Proof. destruct active, first, second; simpl; intuition discriminate. Qed.

Print Assumptions no_reinitialization_of_active_extent.
Print Assumptions initialization_needs_both_checked_slots.
