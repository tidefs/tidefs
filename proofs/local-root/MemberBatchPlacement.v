(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One member's append budget. Receipts are charged even if the member
   stores no payload in this batch. The caller supplies conservative encoded
   record costs and excludes the containment reserve. This model does not
   prove placement completeness, record encoding, or media barriers. *)
Fixpoint spend (free : nat) (records : list nat) : option nat :=
  match records with
  | [] => Some free
  | cost :: rest => if cost <=? free then spend (free - cost) rest else None
  end.

Theorem admitted_member_batch_fits free receipts records remaining :
  spend free (receipts :: records) = Some remaining ->
  receipts + fold_right Nat.add 0 records + remaining = free.
Proof.
  assert (sound : forall xs f r, spend f xs = Some r ->
    fold_right Nat.add 0 xs + r = f).
  { induction xs as [|x xs IH]; intros f r H; simpl in *.
    - now inversion H.
    - destruct (x <=? f) eqn:E; try discriminate.
      apply Nat.leb_le in E. specialize (IH _ _ H). lia. }
  exact (sound (receipts :: records) free remaining).
Qed.

Theorem receipt_authority_pays_without_a_payload free receipts remaining :
  spend free [receipts] = Some remaining -> receipts + remaining = free.
Proof. intro H. pose proof (admitted_member_batch_fits free receipts [] remaining H).
  simpl in *. lia.
Qed.

(* One (member, physical key) slot. After strict preflight for a fresh
   subject, every slot outside the new receipt is absent. Publication can
   change only selected slots. A delete of an absent slot also appends a raw
   record, so running a sweep on fresh subjects is not a free operation. *)
Definition slot_after_put (selected old : bool) := selected || old.
Definition slot_after_sweep (selected old : bool) :=
  if selected then slot_after_put selected old else false.
Theorem fresh_put_needs_no_sweep (selected : bool) :
  slot_after_put selected false = slot_after_sweep selected false.
Proof. now destruct selected. Qed.
Theorem replacement_may_require_sweep :
  slot_after_put false true <> slot_after_sweep false true.
Proof. discriminate. Qed.
Theorem absent_cleanup_can_break_admission free receipt payload tombstone :
  free = receipt + payload -> 0 < tombstone ->
  spend free [receipt; payload] = Some 0 /\
  spend free [receipt; payload; tombstone] = None.
Proof. intros -> H. cbn.
  assert (E: (receipt <=? receipt + payload) = true) by (apply Nat.leb_le; lia).
  rewrite E. replace (receipt + payload - receipt) with payload by lia.
  rewrite Nat.leb_refl, Nat.sub_diag. destruct tombstone; [lia|auto].
Qed.

(* One prepare barrier may cover several manifests. They consume only
   their own ordered leaf generations. Recovering a file still requires
   the selected root, not merely a durable set of batch objects. *)
Definition drain_receipts (all : list nat) (start width : nat) :=
  firstn width (skipn start all).

Theorem drain_receipts_bind_each_chunk all start width i generation :
  nth_error (drain_receipts all start width) i = Some generation ->
  i < width /\ nth_error all (start + i) = Some generation.
Proof.
  unfold drain_receipts. rewrite nth_error_firstn.
  destruct (i <? width) eqn:E; try discriminate.
  rewrite nth_error_skipn. apply Nat.ltb_lt in E. auto.
Qed.

Definition select_drain (old new : nat) (root_selected prepare_verified : bool) :=
  if root_selected then (if prepare_verified then Some new else None) else Some old.

Theorem verified_prepare_alone_does_not_select old new :
  select_drain old new false true = Some old.
Proof. reflexivity. Qed.
Print Assumptions drain_receipts_bind_each_chunk.

(* One prepare reservation is separate from the two ordinary read places.
   Physical reuse requires both kinds of reservation to be absent. *)
Definition raw_window_reusable (readers : nat) (prepare : bool) :=
  (readers =? 0) && negb prepare.

Theorem prepare_blocks_reuse_without_charging_readers readers :
  readers <= 2 -> raw_window_reusable readers true = false.
Proof. intro H. unfold raw_window_reusable. now rewrite andb_false_r. Qed.

(* The successor/stop header is at the append cursor; the next append may
   overwrite it. Only the half-open record prefix is immutable. *)
Theorem later_append_does_not_overlap_prepare start stop append offset :
  start <= offset < stop -> stop <= append -> offset < append.
Proof. lia. Qed.
Print Assumptions later_append_does_not_overlap_prepare.

Definition accept_prepare_completion (owner batch captured_owner captured_batch : nat) :=
  (owner =? captured_owner) && (batch =? captured_batch).

Theorem prepare_completion_matches_current_batch owner batch captured_owner captured_batch :
  accept_prepare_completion owner batch captured_owner captured_batch = true ->
  owner = captured_owner /\ batch = captured_batch.
Proof. unfold accept_prepare_completion. rewrite andb_true_iff, !Nat.eqb_eq. auto. Qed.
Print Assumptions prepare_completion_matches_current_batch.

(* Posting and physical completion are distinct. Releasing another
   member's read cannot certify the whole admitted group. *)
Definition all_readback_ready (results : list bool) := forallb (fun done => done) results.

Theorem one_incomplete_member_prevents_readback prefix suffix :
  all_readback_ready (prefix ++ false :: suffix) = false.
Proof. unfold all_readback_ready. rewrite forallb_app. simpl. now rewrite andb_false_r. Qed.
Print Assumptions one_incomplete_member_prevents_readback.

(* None is still pending; Some false is terminal failure. A failed
   sibling cannot release the remaining pending member or install bytes. *)
Definition all_readback_terminal (results : list (option bool)) :=
  forallb (fun result => match result with Some _ => true | None => false end) results.

Theorem one_pending_member_retains_group before after :
  all_readback_terminal (before ++ None :: after) = false.
Proof. unfold all_readback_terminal. rewrite forallb_app. simpl. now rewrite andb_false_r. Qed.
Print Assumptions one_pending_member_retains_group.

(* A definitely unposted member owns no I/O. An uncertain transfer and a
   known post both retain custody until exact terminal evidence arrives. *)
Inductive read_post := NotSent | Posted | Unknown | Done (valid : bool).

Definition read_drained post :=
  match post with NotSent | Done _ => true | Posted | Unknown => false end.

Definition read_valid post :=
  match post with Done true => true | _ => false end.

Definition read_group_reusable (posts : list read_post) (discarded : bool) :=
  forallb read_drained posts && discarded.

Definition strict_read_group_may_reply (posts : list read_post) (live : bool) :=
  live && (length posts =? 3) && forallb read_valid posts.

Theorem partial_read_post_retains_group before middle after post discarded :
  read_drained post = false ->
  read_group_reusable (before ++ post :: middle ++ NotSent :: after) discarded = false.
Proof.
  intros Pending. unfold read_group_reusable. rewrite forallb_app. cbn.
  now rewrite Pending, andb_false_r.
Qed.

Theorem partial_read_post_never_replies before after live :
  strict_read_group_may_reply (before ++ NotSent :: after) live = false.
Proof.
  unfold strict_read_group_may_reply. rewrite forallb_app. cbn.
  now rewrite !andb_false_r.
Qed.

Theorem drained_partial_group_reuses_only_after_discard valid discarded :
  read_group_reusable [Done valid; NotSent; NotSent] discarded = discarded.
Proof. reflexivity. Qed.

Print Assumptions partial_read_post_retains_group.
Print Assumptions partial_read_post_never_replies.
Print Assumptions drained_partial_group_reuses_only_after_discard.

(* The caller can carry data and dependent-parent obligations across the
   wait, but only the live authority can consume them. This is not root
   selection, even if the whole group validates. *)
Definition data_batch_may_return (terminal same_pool exact_receipts : bool) :=
  terminal && same_pool && exact_receipts.

Theorem no_stale_data_batch_return terminal same_pool exact_receipts :
  data_batch_may_return terminal same_pool exact_receipts = true ->
  terminal = true /\ same_pool = true /\ exact_receipts = true.
Proof. unfold data_batch_may_return. now rewrite !andb_true_iff, and_assoc. Qed.
Print Assumptions no_stale_data_batch_return.

Definition may_retire_buffer (same_image readback_ok : bool) := same_image && readback_ok.

Theorem replaced_buffer_is_never_retired readback_ok :
  may_retire_buffer false readback_ok = false.
Proof. reflexivity. Qed.
Print Assumptions replaced_buffer_is_never_retired.

Definition may_run_queued_sync (posted_terminal cancelled : bool) :=
  posted_terminal && negb cancelled.

Theorem queued_sync_cannot_overtake_posted cancelled :
  may_run_queued_sync false cancelled = false.
Proof. reflexivity. Qed.
Print Assumptions queued_sync_cannot_overtake_posted.

Definition may_install_host_append (all_ranges_written tail_verified : bool) :=
  all_ranges_written && tail_verified.

Theorem failed_host_append_cannot_install tail_verified :
  may_install_host_append false tail_verified = false.
Proof. reflexivity. Qed.
Print Assumptions failed_host_append_cannot_install.

Definition may_serve_hosted_read (pinned record_exact receipt_exact : bool) :=
  pinned && record_exact && receipt_exact.

Theorem hosted_read_requires_pin_and_exact_bytes pinned record_exact receipt_exact :
  may_serve_hosted_read pinned record_exact receipt_exact = true ->
  pinned = true /\ record_exact = true /\ receipt_exact = true.
Proof. unfold may_serve_hosted_read. now rewrite !andb_true_iff, and_assoc. Qed.
Print Assumptions hosted_read_requires_pin_and_exact_bytes.

(* Reply lifetime and physical read custody are separate. *)
Definition hosted_read_pin_held (terminal : bool) (_reply_cancelled : bool) := negb terminal.

Theorem interrupted_hosted_read_keeps_pin : hosted_read_pin_held false true = true.
Proof. reflexivity. Qed.
Print Assumptions interrupted_hosted_read_keeps_pin.

Definition all_hosted_ranges_exact (rows : list bool) := forallb (fun exact => exact) rows.

Theorem one_bad_hosted_range_prevents_reply prefix suffix :
  all_hosted_ranges_exact (prefix ++ false :: suffix) = false.
Proof. unfold all_hosted_ranges_exact. rewrite forallb_app. simpl. now rewrite andb_false_r. Qed.
Print Assumptions one_bad_hosted_range_prevents_reply.

(* A compressed chunk names its decoded length, not its stored length.
   A shorter raw payload is a candidate only. Bind the actual member pair,
   receipt and frame before decoding; bound output by the manifest. *)
Definition within_chunk_envelope (header stored logical : nat) :=
  (header <? stored) && (stored <=? header + logical).

Definition hosted_chunk (pair receipt frame current : bool)
    (header stored logical : nat) (supported charged exact : bool) :=
  if pair && receipt && frame && within_chunk_envelope header stored logical then
    if supported then
      if charged then if exact then if current then Some true else None
                       else Some false
      else None
    else None
  else Some false.

Theorem hosted_chunk_reply_needs_exact_evidence pair receipt frame current
    header stored logical supported charged exact :
  hosted_chunk pair receipt frame current header stored logical supported charged exact = Some true ->
  pair = true /\ receipt = true /\ frame = true /\ current = true /\
  header < stored /\ stored <= header + logical /\
  supported = true /\ charged = true /\ exact = true.
Proof.
  unfold hosted_chunk, within_chunk_envelope. intro H.
  destruct (header <? stored) eqn:L, (stored <=? header + logical) eqn:U;
    destruct pair, receipt, frame, current, supported, charged, exact;
    cbn in H; try discriminate.
  apply Nat.ltb_lt in L. apply Nat.leb_le in U.
  repeat split; assumption.
Qed.

Theorem bad_chunk_cannot_be_replanned current header stored logical supported charged exact :
  hosted_chunk true true false current header stored logical supported charged exact = Some false.
Proof. reflexivity. Qed.

Theorem no_workspace_no_decode current header stored logical exact :
  within_chunk_envelope header stored logical = true ->
  hosted_chunk true true true current header stored logical true false exact = None.
Proof. intros H. unfold hosted_chunk. cbn. now rewrite H. Qed.

(* A cache hit at OPEN does not require the inode in the materialized
   state table. Capture and reply use the same resident projection. *)
Definition resident_identity (cache state : option nat) :=
  match cache with Some id => Some id | None => state end.
Theorem cache_only_transient_identity id :
  resident_identity (Some id) None = Some id.
Proof. reflexivity. Qed.
Print Assumptions hosted_chunk_reply_needs_exact_evidence.
Print Assumptions bad_chunk_cannot_be_replanned.
Print Assumptions no_workspace_no_decode.
Print Assumptions cache_only_transient_identity.

Definition may_reuse_hosted_append_span (reserved terminal fenced : bool) :=
  negb fenced && (negb reserved || terminal).

Theorem posted_append_excludes_reuse fenced :
  may_reuse_hosted_append_span true false fenced = false.
Proof. now destruct fenced. Qed.
Print Assumptions posted_append_excludes_reuse.

Definition may_dispatch_waiting_write (head_done head_failed interrupted : bool) :=
  head_done && negb head_failed && negb interrupted.

Theorem failed_head_never_dispatches_waiting_write done interrupted :
  may_dispatch_waiting_write done true interrupted = false.
Proof. now destruct done. Qed.
Print Assumptions failed_head_never_dispatches_waiting_write.

Definition may_reply_hosted_file (exact same_generation same_version clean : bool) :=
  exact && same_generation && same_version && clean.

Theorem replaced_hosted_file_never_replies_old exact generation clean :
  may_reply_hosted_file exact generation false clean = false.
Proof. now destruct exact, generation. Qed.
Print Assumptions replaced_hosted_file_never_replies_old.

Definition may_reply_hosted_ec (first second assembled : bool) := first && second && assembled.

Theorem unverified_hosted_ec_shard_prevents_reply first assembled :
  may_reply_hosted_ec first false assembled = false.
Proof. now destruct first. Qed.
Print Assumptions unverified_hosted_ec_shard_prevents_reply.

Theorem committed_record_disjoint_from_reserved_append (read_start read_end append_start write_byte : nat) :
  read_start <= write_byte < read_end -> read_end <= append_start -> append_start <= write_byte -> False.
Proof. lia. Qed.
Print Assumptions committed_record_disjoint_from_reserved_append.

Definition hosted_open_allowed (fenced reserved truncating : bool) :=
  negb fenced && negb (reserved && truncating).

Theorem hosted_open_distinguishes_handle_and_mutation :
  hosted_open_allowed false true false = true /\
  hosted_open_allowed false true true = false /\
  (forall reserved truncating, hosted_open_allowed true reserved truncating = false).
Proof. repeat split; reflexivity. Qed.
Print Assumptions hosted_open_distinguishes_handle_and_mutation.
