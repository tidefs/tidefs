From Stdlib Require Import Arith.PeanoNat Lia.

(* A live online checkpoint must not select from a divergent predecessor.
   The Store supplies the comparison and I/O result; this model does not
   validate media, establish Rust refinement, or model a reopen. *)
Inductive replay := Exact | Diverged | ReadFailed.
Inductive decision := Select | Retry | Reopen.

Definition inspect (result : replay) : decision :=
  match result with Exact => Select | Diverged => Reopen | ReadFailed => Retry end.

Definition writer_open (was_open : bool) (result : decision) : bool :=
  match result with Reopen => false | _ => was_open end.

Theorem divergent_prefix_stops_selection_and_mutation :
  forall was_open,
    inspect Diverged <> Select /\ writer_open was_open (inspect Diverged) = false.
Proof. intro; split; [discriminate | reflexivity]. Qed.

Theorem interrupted_read_does_not_change_the_writer :
  forall was_open,
    inspect ReadFailed <> Select /\ writer_open was_open (inspect ReadFailed) = was_open.
Proof. intro; split; [discriminate | reflexivity]. Qed.

Theorem old_fence_cannot_be_cleared_by_a_later_replay :
  forall result, writer_open false (inspect result) = false.
Proof. now destruct result. Qed.

Print Assumptions divergent_prefix_stops_selection_and_mutation.
Print Assumptions interrupted_read_does_not_change_the_writer.
Print Assumptions old_fence_cannot_be_cleared_by_a_later_replay.

(* Retry once on the same prefix request before staging. Only interruption
   and a Linux device I/O error are eligible; a completed (even divergent)
   observation, a short read, and publication I/O are not retried here. *)
Inductive read_result := Data | Interrupted | DeviceError | Short | Failed.
Definition prefix_read (first second : read_result) : read_result :=
  match first with Interrupted | DeviceError => second | _ => first end.

Theorem completed_read_is_not_replaced : forall second,
  prefix_read Data second = Data /\ prefix_read Short second = Short /\
  prefix_read Failed second = Failed.
Proof. now split. Qed.

Theorem one_read_retry_does_not_turn_repeated_failure_into_data :
  prefix_read Interrupted Interrupted <> Data /\ prefix_read DeviceError DeviceError <> Data.
Proof. split; discriminate. Qed.

Theorem failed_read_may_recover_exact_or_divergent_evidence :
  prefix_read DeviceError Data = Data /\ inspect Diverged = Reopen.
Proof. now split. Qed.

Print Assumptions completed_read_is_not_replaced.
Print Assumptions one_read_retry_does_not_turn_repeated_failure_into_data.
Print Assumptions failed_read_may_recover_exact_or_divergent_evidence.

(* Only a used append run has a known zero stop. Cold callers and the
   untouched selected run do not establish that online comparison. *)
Definition stop_observation (used : bool) (observed : replay) : replay :=
  if used then observed else Exact.
Definition stop_writer_open (online used was_open : bool) (observed : replay) : bool :=
  if online then writer_open was_open (inspect (stop_observation used observed)) else was_open.

Theorem confirmed_online_stop_mismatch_requires_reopen : forall was_open,
  inspect (stop_observation true Diverged) = Reopen /\
  stop_writer_open true true was_open Diverged = false.
Proof. now split. Qed.

Theorem missing_stop_observation_does_not_fence : forall online was_open,
  stop_writer_open online true was_open ReadFailed = was_open.
Proof. now destruct online. Qed.

Theorem uninspected_stop_does_not_change_live_guard : forall online was_open observed,
  stop_writer_open online false was_open observed = was_open.
Proof. now destruct online. Qed.

Print Assumptions confirmed_online_stop_mismatch_requires_reopen.
Print Assumptions missing_stop_observation_does_not_fence.
Print Assumptions uninspected_stop_does_not_change_live_guard.

(* The paired selectors, selected descriptor and inventory are checked
   before a successor can stage. The verifier reports invalid completed
   evidence separately from failure to complete a positioned read. *)
Definition exact_selected_metadata (selectors descriptor inventory : replay) : replay :=
  match selectors with
  | Exact => match descriptor with Exact => inventory | _ => descriptor end
  | _ => selectors
  end.

Theorem divergent_selected_inventory_stops_online_mutation : forall was_open,
  inspect (exact_selected_metadata Exact Exact Diverged) <> Select /\
  writer_open was_open (inspect (exact_selected_metadata Exact Exact Diverged)) = false.
Proof. now split. Qed.

Theorem divergent_selected_descriptor_stops_online_mutation : forall was_open inventory,
  inspect (exact_selected_metadata Exact Diverged inventory) <> Select /\
  writer_open was_open (inspect (exact_selected_metadata Exact Diverged inventory)) = false.
Proof. now split. Qed.

Theorem missing_selected_inventory_read_does_not_fence : forall was_open,
  inspect (exact_selected_metadata Exact Exact ReadFailed) = Retry /\
  writer_open was_open (inspect (exact_selected_metadata Exact Exact ReadFailed)) = was_open.
Proof. now split. Qed.

Print Assumptions divergent_selected_inventory_stops_online_mutation.
Print Assumptions divergent_selected_descriptor_stops_online_mutation.
Print Assumptions missing_selected_inventory_read_does_not_fence.

(* Receipt selectors choose one canonical receipt birth after the selected
   span metadata and replay prefix agree. A completed invalid receipt frame
   is divergence; failure to complete its read provides no mismatch. *)
Definition exact_selected_receipt (span receipt : replay) : replay :=
  match span with Exact => receipt | _ => span end.

Theorem divergent_selected_receipt_stops_online_mutation : forall was_open,
  inspect (exact_selected_receipt Exact Diverged) <> Select /\
  writer_open was_open (inspect (exact_selected_receipt Exact Diverged)) = false.
Proof. now split. Qed.

Theorem missing_selected_receipt_read_does_not_fence : forall was_open,
  inspect (exact_selected_receipt Exact ReadFailed) = Retry /\
  writer_open was_open (inspect (exact_selected_receipt Exact ReadFailed)) = was_open.
Proof. now split. Qed.

Print Assumptions divergent_selected_receipt_stops_online_mutation.
Print Assumptions missing_selected_receipt_read_does_not_fence.

(* The framing scan operates on the predecessor already supplied by the
   owner, before staging copies or selectors. An invalid completed sealed
   stream is divergence, not a short read or a clean allocator refusal.
   This classification applies before the first inventory too. *)
Definition writer_after_frame_scan (live was_open : bool) (observed : replay) :=
  if live then match observed with Diverged => false | _ => was_open end else was_open.

Theorem completed_bad_live_frame_closes_writer was_open :
  inspect Diverged <> Select /\ writer_after_frame_scan true was_open Diverged = false.
Proof. split; [discriminate | reflexivity]. Qed.

Theorem incomplete_frame_does_not_close_writer live was_open :
  writer_after_frame_scan live was_open ReadFailed = was_open.
Proof. now destruct live. Qed.

Theorem cold_frame_scan_does_not_change_live_custody was_open observed :
  writer_after_frame_scan false was_open observed = was_open.
Proof. reflexivity. Qed.

Print Assumptions completed_bad_live_frame_closes_writer.
Print Assumptions incomplete_frame_does_not_close_writer.
Print Assumptions cold_frame_scan_does_not_change_live_custody.

(* A clean volume sync on the same held raw singleton has no selector
   writes. Check the existing choice after the member barrier, before
   acknowledging it. This models the observed result, not the device. *)
Definition clean_volume_ack (barrier_ok : bool) (observed : replay) : bool :=
  barrier_ok && match inspect observed with Select => true | _ => false end.

Theorem clean_volume_ack_requires_barrier_and_exact_choice barrier_ok observed :
  clean_volume_ack barrier_ok observed = true <-> barrier_ok = true /\ observed = Exact.
Proof. destruct barrier_ok, observed; simpl; intuition discriminate. Qed.

Theorem divergent_clean_volume_choice_fences was_open :
  clean_volume_ack true Diverged = false /\ writer_open was_open (inspect Diverged) = false.
Proof. now split. Qed.

Theorem unread_clean_volume_choice_refuses_without_fencing was_open :
  clean_volume_ack true ReadFailed = false /\ writer_open was_open (inspect ReadFailed) = was_open.
Proof. now split. Qed.

Print Assumptions clean_volume_ack_requires_barrier_and_exact_choice.
Print Assumptions divergent_clean_volume_choice_fences.
Print Assumptions unread_clean_volume_choice_refuses_without_fencing.

(* The singleton's fixed selectors and the exact selected frame are distinct
   observations. The latter is read only after the selectors match. *)
Theorem clean_singleton_ack_requires_selected_frame barrier_ok selectors frame :
  clean_volume_ack barrier_ok (exact_selected_receipt selectors frame) = true <->
  barrier_ok = true /\ selectors = Exact /\ frame = Exact.
Proof. destruct barrier_ok, selectors, frame; simpl; intuition discriminate. Qed.

Theorem clean_singleton_bad_selected_frame_fences was_open :
  clean_volume_ack true (exact_selected_receipt Exact Diverged) = false /\
  writer_open was_open (inspect (exact_selected_receipt Exact Diverged)) = false.
Proof. now split. Qed.

Theorem clean_singleton_unread_selected_frame_refuses was_open :
  clean_volume_ack true (exact_selected_receipt Exact ReadFailed) = false /\
  writer_open was_open (inspect (exact_selected_receipt Exact ReadFailed)) = was_open.
Proof. now split. Qed.

Print Assumptions clean_singleton_ack_requires_selected_frame.
Print Assumptions clean_singleton_bad_selected_frame_fences.
Print Assumptions clean_singleton_unread_selected_frame_refuses.

(* On the ordinary raw singleton the selected receipt authenticates the
   indexed Pool root. A clean barrier reads that root only after both prior
   checks succeed, and never uses an older receipt or root as a fallback. *)
Definition clean_singleton_choice selectors receipt root :=
  exact_selected_receipt (exact_selected_receipt selectors receipt) root.

Theorem clean_singleton_ack_requires_selected_root barrier selectors receipt root :
  clean_volume_ack barrier (clean_singleton_choice selectors receipt root) = true <->
  barrier = true /\ selectors = Exact /\ receipt = Exact /\ root = Exact.
Proof. destruct barrier, selectors, receipt, root; simpl; intuition discriminate. Qed.

Theorem clean_singleton_bad_selected_root_fences was_open :
  clean_volume_ack true (clean_singleton_choice Exact Exact Diverged) = false /\
  writer_open was_open (inspect (clean_singleton_choice Exact Exact Diverged)) = false.
Proof. now split. Qed.

Theorem clean_singleton_unread_selected_root_refuses was_open :
  clean_volume_ack true (clean_singleton_choice Exact Exact ReadFailed) = false /\
  writer_open was_open (inspect (clean_singleton_choice Exact Exact ReadFailed)) = was_open.
Proof. now split. Qed.

Print Assumptions clean_singleton_ack_requires_selected_root.
Print Assumptions clean_singleton_bad_selected_root_fences.
Print Assumptions clean_singleton_unread_selected_root_refuses.

(* Each held member supplies its own identity-bound comparison result.
   An unreadable member cannot hide divergence on the other member. *)
Definition mirror_choice (a b : replay) : replay :=
  match a, b with
  | Diverged, _ | _, Diverged => Diverged
  | ReadFailed, _ | _, ReadFailed => ReadFailed
  | Exact, Exact => Exact
  end.

Theorem clean_mirror_ack_requires_both_choices barrier_ok a b :
  clean_volume_ack barrier_ok (mirror_choice a b) = true <->
  barrier_ok = true /\ a = Exact /\ b = Exact.
Proof. destruct barrier_ok, a, b; simpl; intuition discriminate. Qed.

Theorem unread_member_cannot_hide_mirror_divergence was_open :
  writer_open was_open (inspect (mirror_choice ReadFailed Diverged)) = false /\
  writer_open was_open (inspect (mirror_choice Diverged ReadFailed)) = false.
Proof. now split. Qed.

Print Assumptions clean_mirror_ack_requires_both_choices.
Print Assumptions unread_member_cannot_hide_mirror_divergence.

(* The complete two-member ordinary Pool calls the Store's exact selector
   and frame check per member, after its existing clean barrier. Dirty
   publication still supplies only the selector observation to this fold. *)
Theorem clean_mirror_ack_requires_both_selected_frames barrier sa fa sb fb :
  clean_volume_ack barrier
    (mirror_choice (exact_selected_receipt sa fa) (exact_selected_receipt sb fb)) = true <->
  barrier = true /\ sa = Exact /\ fa = Exact /\ sb = Exact /\ fb = Exact.
Proof. destruct barrier, sa, fa, sb, fb; simpl; intuition discriminate. Qed.

Theorem clean_mirror_frame_divergence_fences_through_peer_read_failure was_open :
  writer_open was_open (inspect (mirror_choice ReadFailed (exact_selected_receipt Exact Diverged))) = false /\
  writer_open was_open (inspect (mirror_choice (exact_selected_receipt Exact Diverged) ReadFailed)) = false.
Proof. now split. Qed.

Print Assumptions clean_mirror_ack_requires_both_selected_frames.
Print Assumptions clean_mirror_frame_divergence_fences_through_peer_read_failure.

(* Exact means an authenticated read of the held birth. The Pool checks
   the roster once, compares the second receipt's wire image before reading
   its root, and verifies both roots against the same digest. If the first
   receipt is unreadable, checking the second can still establish damage. *)
Definition clean_mirror_root_choice sa fa ra sb fb rb (same_receipt : bool) :=
  mirror_choice (clean_singleton_choice sa fa ra)
    (clean_singleton_choice sb fb (if same_receipt then rb else Diverged)).

Theorem clean_mirror_ack_requires_both_exact_roots barrier sa fa ra sb fb rb same_receipt :
  clean_volume_ack barrier (clean_mirror_root_choice sa fa ra sb fb rb same_receipt) = true <->
  barrier = true /\ sa = Exact /\ fa = Exact /\ ra = Exact /\
  sb = Exact /\ fb = Exact /\ rb = Exact /\ same_receipt = true.
Proof. destruct barrier, sa, fa, ra, sb, fb, rb, same_receipt; simpl; intuition discriminate. Qed.

Theorem clean_mirror_bad_root_fences_despite_unread_peer was_open :
  writer_open was_open (inspect (clean_mirror_root_choice Exact Exact Diverged ReadFailed Exact Exact true)) = false /\
  writer_open was_open (inspect (clean_mirror_root_choice ReadFailed Exact Exact Exact Exact Diverged true)) = false.
Proof. now split. Qed.

Theorem clean_mirror_receipt_disagreement_fences was_open :
  writer_open was_open (inspect (clean_mirror_root_choice Exact Exact Exact Exact Exact Exact false)) = false.
Proof. reflexivity. Qed.

Print Assumptions clean_mirror_ack_requires_both_exact_roots.
Print Assumptions clean_mirror_bad_root_fences_despite_unread_peer.
Print Assumptions clean_mirror_receipt_disagreement_fences.

(* A selected empty append run has no zero-stop promise. An old-epoch
   or incomplete frame that cold replay ignores is still an empty run.
   Compare the actual cold replay frontier, not the cached zero-length slice. *)
Inductive first_append := Ignored | Replayed (end_offset : nat) | Unreadable.
Definition compare_empty_frontier (start : nat) (observed : first_append) : replay :=
  match observed with
  | Ignored => Exact
  | Replayed end_offset => if Nat.eqb end_offset start then Exact else Diverged
  | Unreadable => ReadFailed
  end.

Theorem complete_first_append_blocks_turnover start len was_open :
  let result := inspect (compare_empty_frontier start (Replayed (S (start + len)))) in
  result = Reopen /\ writer_open was_open result = false.
Proof.
  cbv zeta. unfold compare_empty_frontier.
  assert (H : S (start + len) <> start) by lia.
  now apply Nat.eqb_neq in H as ->.
Qed.

Theorem ignored_first_bytes_allow_empty_turnover start :
  inspect (compare_empty_frontier start Ignored) = Select.
Proof. reflexivity. Qed.

Theorem unreadable_first_append_stops_turnover_without_fencing start was_open :
  let result := inspect (compare_empty_frontier start Unreadable) in
  result = Retry /\ writer_open was_open result = was_open.
Proof. now split. Qed.

Print Assumptions complete_first_append_blocks_turnover.
Print Assumptions ignored_first_bytes_allow_empty_turnover.
Print Assumptions unreadable_first_append_stops_turnover_without_fencing.

(* Relocation is the first full payload observation for a framed retained
   PUT. A destination transfer is not an observation of that source. *)
Definition after_copy_source (prefix source : replay) : decision :=
  inspect (match prefix with Exact => source | _ => prefix end).

Theorem divergent_copy_source_requires_reopen was_open :
  writer_open was_open (after_copy_source Exact Diverged) = false.
Proof. reflexivity. Qed.

Theorem incomplete_copy_source_remains_retryable was_open :
  after_copy_source Exact ReadFailed = Retry /\
  writer_open was_open (after_copy_source Exact ReadFailed) = was_open.
Proof. now split. Qed.

Print Assumptions divergent_copy_source_requires_reopen.
Print Assumptions incomplete_copy_source_remains_retryable.
