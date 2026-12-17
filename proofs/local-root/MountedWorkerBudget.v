(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.

(* The successful compare/exchange is the admission point. Inline calls do
   not increase the active count; only joined calls release their slots. *)
Definition acquire cap used requested :=
  if used + requested <=? cap then used + requested else used.

Theorem admission_preserves_cap cap used requested :
  used <= cap -> acquire cap used requested <= cap.
Proof. intros H. unfold acquire. destruct (used + requested <=? cap) eqn:E.
  - now apply Nat.leb_le in E.
  - exact H.
Qed.

Theorem join_preserves_cap cap used released :
  used <= cap -> used - released <= cap.
Proof. lia. Qed.

(* The optional CAS checks the total (foreground plus optional) at the
   same point that it debits its one worker. A foreground CAS can use cap. *)
Definition acquire_optional cap used :=
  if S used <? cap then Some (S used) else None.

Theorem optional_acquisition_leaves_one_slot cap used next :
  acquire_optional cap used = Some next -> next = S used /\ S next <= cap.
Proof.
  unfold acquire_optional. destruct (S used <? cap) eqn:E; try discriminate.
  apply Nat.ltb_lt in E. intros [= <-]. lia.
Qed.

(* The adapter tracks outstanding replies in addition to worker credits.
   Fixed direct and buffered requests can share with their own kind. *)
Definition accepts_fixed_reply (fixed buffered : bool) (pending : list bool) :=
  (length pending <? 2) &&
  forallb (fun job => if buffered then job else fixed && negb job) pending.

Theorem fixed_replies_remain_bounded fixed buffered pending :
  accepts_fixed_reply fixed buffered pending = true -> length (buffered :: pending) <= 2.
Proof.
  unfold accepts_fixed_reply. rewrite andb_true_iff.
  intros [Count _]. apply Nat.ltb_lt in Count. simpl. lia.
Qed.

Theorem other_direct_reply_is_exclusive pending :
  accepts_fixed_reply false false pending = true -> pending = nil.
Proof. destruct pending as [|job pending]; [reflexivity|].
  unfold accepts_fixed_reply. rewrite andb_true_iff.
  cbn. intros [_ H]. discriminate.
Qed.

Theorem fixed_direct_can_share_second_reply : accepts_fixed_reply true false (false :: nil) = true.
Proof. reflexivity. Qed.

Theorem fixed_replies_do_not_mix fixed buffered pending job :
  accepts_fixed_reply fixed buffered pending = true -> In job pending -> job = buffered.
Proof.
  unfold accepts_fixed_reply. rewrite andb_true_iff. intros [_ H] InJob.
  rewrite forallb_forall in H. specialize (H job InJob).
  destruct buffered, job, fixed; simpl in H; congruence.
Qed.

Definition joins_handle (handle : nat) (jobs : list nat) :=
  filter (Nat.eqb handle) jobs.

Theorem closing_joins_only_own_fixed_replies owner jobs other :
  In other (joins_handle owner jobs) -> other = owner.
Proof.
  unfold joins_handle. rewrite filter_In. intros [_ Same].
  now apply Nat.eqb_eq in Same.
Qed.

Print Assumptions fixed_replies_remain_bounded.
Print Assumptions other_direct_reply_is_exclusive.
Print Assumptions fixed_direct_can_share_second_reply.
Print Assumptions fixed_replies_do_not_mix.
Print Assumptions closing_joins_only_own_fixed_replies.

(* Keep the aligned 4 KiB request and validate at most one bounded frame.
   The reply is clipped to pinned EOF, with a minimum useful payload. *)
Definition fixed_page_reply_length size offset := Nat.min (size - offset) 4096.

Definition fixed_page_plan fixed buffered aligned size offset chunk :=
  fixed && buffered && aligned && (2048 <=? fixed_page_reply_length size offset) &&
  (4096 <=? chunk) && (chunk <=? 131072).

Theorem small_fixed_reply_is_bounded_by_pinned_eof fixed buffered aligned size offset chunk :
  fixed_page_plan fixed buffered aligned size offset chunk = true ->
  fixed = true /\ buffered = true /\ aligned = true /\
  2048 <= fixed_page_reply_length size offset /\ fixed_page_reply_length size offset <= 4096 /\
  offset + fixed_page_reply_length size offset <= size /\ 4096 <= chunk /\ chunk <= 131072.
Proof.
  unfold fixed_page_plan, fixed_page_reply_length.
  repeat rewrite andb_true_iff. repeat rewrite Nat.leb_le.
  pose proof (Nat.le_min_l (size - offset) 4096).
  pose proof (Nat.le_min_r (size - offset) 4096).
  intuition lia.
Qed.

Theorem fixed_reply_cannot_spend_third_slot fixed buffered pending :
  length pending >= 2 -> accepts_fixed_reply fixed buffered pending = false.
Proof.
  unfold accepts_fixed_reply. intro Full.
  apply Nat.ltb_ge in Full. now rewrite Full.
Qed.

Print Assumptions small_fixed_reply_is_bounded_by_pinned_eof.
Print Assumptions fixed_reply_cannot_spend_third_slot.

(* This signal is only a worker scheduling hint, not a byte or view proof.
   Times are monotonically sampled in milliseconds in this model. *)
Definition recent_fixed_page_hit (hit : option nat) now :=
  match hit with
  | Some then_ => (then_ <=? now) && (now - then_ <? 25)
  | None => false
  end.

Theorem no_fixed_page_hit_runs_inline now : recent_fixed_page_hit None now = false.
Proof. reflexivity. Qed.

Theorem expired_fixed_page_hit_runs_inline hit now :
  hit + 25 <= now -> recent_fixed_page_hit (Some hit) now = false.
Proof.
  intro Expired. assert (Old : 25 <= now - hit) by lia.
  apply Nat.ltb_ge in Old. simpl. rewrite Old. now destruct (hit <=? now).
Qed.

Print Assumptions no_fixed_page_hit_runs_inline.
Print Assumptions expired_fixed_page_hit_runs_inline.

(* Transient views belong to the same admitted workers as retained views.
   No transient is inserted in the two-entry retained registry. *)
Definition transient_read_view fixed buffered worker memory clean :=
  fixed && buffered && worker && memory && clean.

Theorem transient_view_needs_fixed_credited_buffered_request fixed buffered worker memory clean :
  transient_read_view fixed buffered worker memory clean = true ->
  fixed = true /\ buffered = true /\ worker = true /\ memory = true /\ clean = true.
Proof. unfold transient_read_view. repeat rewrite andb_true_iff. tauto. Qed.

Theorem two_slots_bound_transient_views (transient : list bool) pending :
  length transient <= length pending -> accepts_fixed_reply true true pending = true ->
  S (length transient) <= 2.
Proof.
  unfold accepts_fixed_reply. rewrite andb_true_iff. intros Bound [Available _].
  apply Nat.ltb_lt in Available. lia.
Qed.

Print Assumptions transient_view_needs_fixed_credited_buffered_request.
Print Assumptions two_slots_bound_transient_views.

(* A larger cache fill does not grant another member read or enlarge the
   caller's reply. Limits here are in complete 4 KiB pages. *)
Definition verified_forward_pages frame_remaining file_remaining :=
  Nat.min 8 (Nat.min frame_remaining file_remaining).

Theorem verified_forward_window_stays_within_frame_and_file frame_remaining file_remaining :
  let pages := verified_forward_pages frame_remaining file_remaining in
  pages <= 8 /\ pages <= frame_remaining /\ pages <= file_remaining.
Proof.
  unfold verified_forward_pages. repeat split; lia.
Qed.

Definition select_fixed_window repeated credited verified frame_remaining file_remaining :=
  if repeated && credited && verified
  then verified_forward_pages frame_remaining file_remaining else 0.

Theorem fixed_window_requires_repeat_credit_and_verification
    repeated credited verified frame_remaining file_remaining :
  1 < select_fixed_window repeated credited verified frame_remaining file_remaining ->
  repeated = true /\ credited = true /\ verified = true.
Proof.
  unfold select_fixed_window. destruct repeated, credited, verified; simpl; tauto || lia.
Qed.

Print Assumptions verified_forward_window_stays_within_frame_and_file.
Print Assumptions fixed_window_requires_repeat_credit_and_verification.

(* Charge one overhead plus complete payload pages under the same budgets. *)
Definition forward_pages room overhead verified :=
  Nat.min verified ((room - overhead) / 4096).

Theorem forward_prefix_is_funded room overhead verified :
  overhead <= room ->
  overhead + forward_pages room overhead verified * 4096 <= room.
Proof.
  intro Fits. unfold forward_pages.
  pose proof (Nat.le_min_r verified ((room - overhead) / 4096)).
  pose proof (Nat.div_mod (room - overhead) 4096 ltac:(lia)). lia.
Qed.

Theorem forward_prefix_is_maximal room overhead verified pages :
  pages <= verified -> overhead + pages * 4096 <= room ->
  pages <= forward_pages room overhead verified.
Proof.
  intros Verified Fits. unfold forward_pages. apply Nat.min_glb; [exact Verified|].
  apply Nat.div_le_lower_bound; lia.
Qed.

Print Assumptions forward_prefix_is_funded.
Print Assumptions forward_prefix_is_maximal.

(* One live wider fill offers bytes beyond the demanded page. The
   fallback adds nothing to the wider fill's retained-byte counter. *)
Definition forward_fill_activity (live : bool) (offered retained : nat) :=
  if live then (1, (offered, retained)) else (0, (0, 0)).

Theorem revoked_forward_fill_records_nothing offered retained :
  forward_fill_activity false offered retained = (0, (0, 0)).
Proof. reflexivity. Qed.

Theorem forward_activity_sum_bounds_retention live offered retained previous_offered previous_retained :
  retained <= offered -> previous_retained <= previous_offered ->
  let '(_, (extra_offered, extra_retained)) := forward_fill_activity live offered retained in
  previous_retained + extra_retained <= previous_offered + extra_offered.
Proof. intros. destruct live; simpl; lia. Qed.

Print Assumptions revoked_forward_fill_records_nothing.
Print Assumptions forward_activity_sum_bounds_retention.

(* The mask carries only untouched pages of an intact forward window. *)
Definition touch_forward_page untouched hit := untouched && negb hit.

Theorem first_forward_touch_is_counted_once untouched :
  touch_forward_page untouched true = false.
Proof. now destruct untouched. Qed.

Theorem forward_touch_cannot_restore_an_accounted_page hit :
  touch_forward_page false hit = false.
Proof. reflexivity. Qed.

Print Assumptions first_forward_touch_is_counted_once.
Print Assumptions forward_touch_cannot_restore_an_accounted_page.

(* One turn leaves byte headroom after the paid table growth and prefix. *)
Theorem forward_headroom_stays_free room head overhead verified :
  head + overhead <= room ->
  overhead + forward_pages (room - head) overhead verified * 4096 + head <= room.
Proof.
  intro Fits.
  pose proof (forward_prefix_is_funded (room - head) overhead verified ltac:(lia)). lia.
Qed.

Print Assumptions forward_headroom_stays_free.

(* The limit is a size test, not permission to retain a different source. *)
Definition retain_pinned_manifest capacity cap available same_pair :=
  (Nat.leb capacity cap && Nat.leb capacity available && same_pair)%bool.

Theorem retained_pinned_manifest_fits_budget capacity cap available same_pair :
  retain_pinned_manifest capacity cap available same_pair = true -> capacity <= available.
Proof.
  unfold retain_pinned_manifest. rewrite !Bool.andb_true_iff.
  intros [[_ Fits] _]. now apply Nat.leb_le in Fits.
Qed.

Theorem stale_pinned_manifest_does_not_retain capacity cap available :
  retain_pinned_manifest capacity cap available false = false.
Proof. unfold retain_pinned_manifest. now rewrite Bool.andb_false_r. Qed.

Print Assumptions retained_pinned_manifest_fits_budget.
Print Assumptions stale_pinned_manifest_does_not_retain.

(* The held index prices the entire request, including framing. Narrower
   payloads use the same end bound and a complete transfer witness. *)
Definition vectored_frame_ok start payload framing data_end received :=
  ((32 * 1024 <=? payload) && (payload <=? 256 * 1024)
    && (start + (framing + payload) <=? data_end)
    && (received =? framing + payload))%bool.

Theorem complete_vectored_frame_stays_within_index start payload framing data_end received :
  vectored_frame_ok start payload framing data_end received = true ->
  received = framing + payload /\ start + received <= data_end.
Proof.
  unfold vectored_frame_ok. rewrite !Bool.andb_true_iff.
  intros [[[_ _] Bound] Received].
  apply Nat.leb_le in Bound. apply Nat.eqb_eq in Received. lia.
Qed.

Print Assumptions complete_vectored_frame_stays_within_index.

(* Reason counters neither grant retention nor classify unusable bytes. *)
Definition manifest_retention_reasons usable capacity cap available current :=
  ((usable && (cap <? capacity))%bool,
   (usable && (capacity <=? cap) && current && (available <? capacity))%bool).

Theorem manifest_retention_reasons_disjoint usable capacity cap available current :
  manifest_retention_reasons usable capacity cap available current <> (true, true).
Proof.
  unfold manifest_retention_reasons. intro Both.
  injection Both as Size Budget.
  rewrite Bool.andb_true_iff in Size.
  rewrite !Bool.andb_true_iff in Budget.
  destruct Size as [_ TooLarge]. destruct Budget as [[[_ Fits] _] _].
  apply Nat.ltb_lt in TooLarge. apply Nat.leb_le in Fits. lia.
Qed.

Print Assumptions manifest_retention_reasons_disjoint.

Definition fresh_foreign_xattr fixed value_reply inode other age :=
  fixed && value_reply && negb (inode =? other) && (age <? 25).

Theorem foreign_xattr_can_only_request_existing_credit fixed value_reply inode other age room :
  fresh_foreign_xattr fixed value_reply inode other age && room = true ->
  fixed = true /\ value_reply = true /\ inode <> other /\ age < 25 /\ room = true.
Proof.
  unfold fresh_foreign_xattr. rewrite !Bool.andb_true_iff.
  intros [[[[F V] Other] Age] Room].
  apply Bool.negb_true_iff in Other. apply Nat.eqb_neq in Other.
  apply Nat.ltb_lt in Age. tauto.
Qed.

Print Assumptions foreign_xattr_can_only_request_existing_credit.

Definition metadata_dispatch_count admitted size_eligible page_hot metadata_hot :=
  admitted && negb size_eligible && negb page_hot && metadata_hot.

Theorem counted_dispatch_requires_the_metadata_hint admitted size_eligible page_hot metadata_hot :
  metadata_dispatch_count admitted size_eligible page_hot metadata_hot = true ->
  admitted = true /\ size_eligible = false /\ page_hot = false /\ metadata_hot = true.
Proof.
  unfold metadata_dispatch_count. rewrite !Bool.andb_true_iff.
  intros [[[Admitted Size] Page] Metadata].
  apply Bool.negb_true_iff in Size, Page. tauto.
Qed.

Print Assumptions counted_dispatch_requires_the_metadata_hint.

(* The report projects the same paid charges, not the file storage they describe. *)
Definition allocation_map_charge (live roots : nat) := live + roots.

Theorem allocation_map_sample_is_a_subset live roots other inode_budget :
  allocation_map_charge live roots + other <= inode_budget ->
  allocation_map_charge live roots <= inode_budget.
Proof. lia. Qed.

Print Assumptions allocation_map_sample_is_a_subset.
