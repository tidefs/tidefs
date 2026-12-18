(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
Require Import RawCheckpointWindow.

(* The member offers one barrier for both sets of staged writes. Its I/O
   contract: a successful barrier makes every preceding write durable.
   Metadata and copied frames are checked separately after that barrier;
   either failure prevents the first selector write. Before selection all
   staged addresses must be outside the predecessor's held extents. *)
Section Staging.
  Variable held : list extent.
  Variable copies metadata : extent.

  Theorem staging_does_not_change_predecessor x :
    avoids held copies -> avoids held metadata ->
    (covers copies x \/ covers metadata x) ->
    ~ exists old, In old held /\ covers old x.
  Proof.
    intros C M [Copy|Meta].
    - exact (reserve_preserves_predecessor held copies x C Copy).
    - exact (reserve_preserves_predecessor held metadata x M Meta).
  Qed.
End Staging.

Inductive handoff := BeforeBarrier | BeforeFirstSelector | AfterFirstSelector | AfterBothSelectors.
Definition selectable phase :=
  match phase with AfterFirstSelector | AfterBothSelectors => True | _ => False end.
Definition can_append phase := phase = AfterBothSelectors.

Definition advance (written durable copies_match metadata_match : bool) :=
  if written && durable then
    if copies_match && metadata_match then AfterFirstSelector else BeforeFirstSelector
  else BeforeBarrier.

Theorem selection_requires_the_whole_durable_verified_stage written durable copies_match metadata_match :
  selectable (advance written durable copies_match metadata_match) ->
  written = true /\ durable = true /\ copies_match = true /\ metadata_match = true.
Proof. destruct written, durable, copies_match, metadata_match; simpl; tauto. Qed.

Theorem one_verified_selector_does_not_grant_append :
  ~ can_append AfterFirstSelector.
Proof. discriminate. Qed.

(* The positioned read returns a complete checked range. Both decoders
   authenticate the same payload and framing before observing the digest.
   This abstracts allocation, not byte decoding or media behavior. *)
Section Readback.
  Context {Byte Digest : Type}.
  Variable verify : list Byte -> list Byte -> option Digest.
  Variable equal : Digest -> Digest -> bool.

  Definition inspect expected payload framing :=
    match verify payload framing with
    | Some observed => equal expected observed
    | None => false
    end.

  Theorem borrowing_the_positioned_read_preserves_witness expected payload framing :
    inspect expected (map (fun b => b) payload) framing =
    inspect expected payload framing.
  Proof. now rewrite map_id. Qed.

  Theorem invalid_readback_cannot_select expected payload framing metadata :
    verify payload framing = None ->
    ~ selectable (advance true true (inspect expected payload framing) metadata).
  Proof. intros Invalid. unfold inspect. now rewrite Invalid. Qed.
End Readback.

(* One admitted copy list on the serial Linux path. Each indexed payload
   has a fixed-size header. Its source framing may be older; the staged
   destination always uses the current footer and integrity trailer.
   This counts copy data only: no prefix replay, inventory, or barrier. *)
Section CopyQuote.
  Variables header framing : nat.

  Definition frame_bytes payload := header + payload + framing.
  Fixpoint copy_write_bytes (payloads : list nat) : nat :=
    match payloads with
    | nil => 0
    | p :: rest => frame_bytes p + copy_write_bytes rest
    end.

  Fixpoint copy_read_bytes (copies : list (nat * nat)) : nat :=
    match copies with
    | nil => 0
    | (p, source_framing) :: rest =>
        header + p + source_framing + frame_bytes p + copy_read_bytes rest
    end.

  Theorem current_frame_quote_covers_copy_reads copies :
    Forall (fun copy => snd copy <= framing) copies ->
    copy_read_bytes copies <= 2 * copy_write_bytes (map fst copies).
  Proof.
    induction copies as [|[p source] rest IH]; simpl; intros A.
    - lia.
    - inversion A as [|? ? Source Rest]. cbn in Source.
      specialize (IH Rest). unfold frame_bytes in *. lia.
  Qed.

  Theorem current_sources_make_the_quote_exact copies :
    Forall (fun copy => snd copy = framing) copies ->
    copy_read_bytes copies = 2 * copy_write_bytes (map fst copies).
  Proof.
    induction copies as [|[p source] rest IH]; simpl; intros A.
    - reflexivity.
    - inversion A as [|? ? Source Rest]. cbn in Source.
      specialize (IH Rest). unfold frame_bytes in *. lia.
  Qed.

  Definition serial_tail_bytes payloads :=
    fold_right Nat.max 0 (map (fun p => p + framing) payloads).

  Theorem serial_tail_quote_covers_each_buffer copies p source :
    Forall (fun copy => snd copy <= framing) copies ->
    In (p, source) copies ->
    p + source <= serial_tail_bytes (map fst copies) /\
    p + framing <= serial_tail_bytes (map fst copies).
  Proof.
    intros A I. apply Forall_forall with (x := (p, source)) in A; auto.
    assert (B : In p (map fst copies)). { exact (in_map fst copies (p, source) I). }
    assert (C : forall ps, In p ps -> p + framing <= serial_tail_bytes ps).
    { induction ps as [|q rest IH]; simpl.
      - contradiction.
      - intros [E|Here].
        + subst q. apply Nat.le_max_l.
        + eapply Nat.le_trans; [apply IH; exact Here|apply Nat.le_max_r]. }
    specialize (C _ B). cbn in A. lia.
  Qed.
End CopyQuote.

(* Nonempty inventory, no repair or retry. This is the control-I/O suffix
   only, after validating the predecessor. Copy readback occurs after the
   prepare barrier and before this suffix can verify or select metadata. *)
Section InventoryControl.
  Variables descriptor selector : nat.
  Inductive transfer := Read (n : nat) | Write (n : nat) | Sync.

  Definition prepare inventory := Write inventory :: Write descriptor :: Sync :: nil.
  Definition selector_copy := Write selector :: Sync :: Read selector :: nil.
  Definition control_trace inventory (copies_match inventory_match descriptor_match : bool) :=
    prepare inventory ++
      (if copies_match then
        Read inventory ::
          (if inventory_match then
             Read descriptor ::
               (if descriptor_match then selector_copy ++ selector_copy else nil)
           else nil)
       else nil).

  Definition charge (op : transfer) '(r, w, s) :=
    match op with
    | Read n => (n + r, w, s)
    | Write n => (r, n + w, s)
    | Sync => (r, w, S s)
    end.

  Definition cost trace := fold_right charge (0, 0, 0) trace.

  Theorem completed_inventory_control_cost inventory :
    cost (control_trace inventory true true true) =
    (inventory + descriptor + 2 * selector,
     inventory + descriptor + 2 * selector, 3).
  Proof. cbn. f_equal. f_equal; lia. Qed.

  Theorem damaged_copy_spends_prepare_only inventory :
    cost (control_trace inventory false true true) = (0, inventory + descriptor, 1).
  Proof. cbn. now rewrite Nat.add_0_r. Qed.

  Theorem bad_inventory_cannot_spend_descriptor_or_selector_reads inventory :
    cost (control_trace inventory true false true) =
    (inventory, inventory + descriptor, 1).
  Proof. cbn. now rewrite !Nat.add_0_r. Qed.

  Theorem bad_descriptor_cannot_spend_selector_writes inventory :
    cost (control_trace inventory true true false) =
    (inventory + descriptor, inventory + descriptor, 1).
  Proof. cbn. now rewrite !Nat.add_0_r. Qed.
End InventoryControl.

(* One current-format window that starts at a selected inventory. Charge
   a prefetched header to the frame it belongs to, not to the previous PUT.
   With no fallback or retry, each fully replayed frame then costs at most
   its framed size in requested bytes, and at most two read operations. *)
Section PredecessorWindow.
  Variables header framing footer : nat.
  Hypothesis footer_fits : footer <= framing.
  Inductive frame := Put (payload : nat) (paired : bool) | DeleteOrRetire.
  Definition prefix_bytes entry :=
    match entry with
    | Put _ paired => header + (if paired then framing else footer)
    | DeleteOrRetire => header + framing
    end.
  Definition frame_width entry :=
    match entry with Put payload _ => header + framing + payload | DeleteOrRetire => header + framing end.

  Definition trace_bytes trace := fold_right Nat.add 0 (map prefix_bytes trace).
  Definition trace_width trace := fold_right Nat.add 0 (map frame_width trace).

  Theorem replay_fit_bounds_clean_window trace remaining width :
    trace_width trace + remaining <= width ->
    trace_bytes trace + (if header <=? remaining then header else 0) <= width.
  Proof.
    assert (Frames : trace_bytes trace <= trace_width trace).
    { unfold trace_bytes, trace_width.
      induction trace as [|[p []|] rest IH]; cbn; lia. }
    destruct (header <=? remaining) eqn:Stop.
    - apply Nat.leb_le in Stop. lia.
    - lia.
  Qed.

  Theorem replay_fit_bounds_record_count trace width :
    trace_width trace <= width -> (header + framing) * length trace <= width.
  Proof.
    assert (Frames : (header + framing) * length trace <= trace_width trace).
    { unfold trace_width.
      induction trace as [|[p b|] rest IH]; cbn; rewrite ?Nat.mul_succ_r; lia. }
    lia.
  Qed.

  Theorem empty_selected_window_reads_no_frames trace :
    0 < header + framing -> trace_width trace <= 0 -> trace = nil.
  Proof. unfold trace_width. destruct trace as [|[p b|] rest]; cbn; intros H W; [reflexivity|lia|lia]. Qed.
End PredecessorWindow.

(* The online owner already knows the exact span selection. Check both
   decoded copies before using either as a descriptor address. Cold recovery
   has no such owner-held expectation and is outside this model. *)
Section ExpectedPredecessor.
  Context {Selection : Type}.
  Variable equal : Selection -> Selection -> bool.
  Hypothesis equal_exact : forall a b, equal a b = true -> a = b.

  Definition follow expected (first second : option Selection) :=
    match first, second with
    | Some a, Some b => if equal a expected && equal b expected then Some a else None
    | _, _ => None
    end.

  Theorem online_follows_only_the_expected_predecessor expected first second observed :
    follow expected first second = Some observed ->
    first = Some expected /\ second = Some expected /\ observed = expected.
  Proof.
    destruct first as [a|], second as [b|]; cbn; try discriminate.
    destruct (equal a expected && equal b expected) eqn:Match; try discriminate.
    intros H. inversion H; subst observed.
    apply andb_true_iff in Match as [A B].
    apply equal_exact in A, B. now subst a b.
  Qed.
End ExpectedPredecessor.

(* The online receipt check authorizes a physical read, not a birth or a
   digest. Strict body verification is still required after authorization. *)
Section ExpectedReceiptLocation.
  Context {Location : Type}.
  Variable equal : option Location -> option Location -> bool.
  Hypothesis equal_exact : forall a b, equal a b = true -> a = b.

  Definition authorize_read expected replayed :=
    if equal expected replayed then replayed else None.

  Theorem online_receipt_read_requires_exact_location expected replayed location :
    authorize_read expected replayed = Some location ->
    expected = Some location /\ replayed = Some location.
  Proof.
    unfold authorize_read. destruct (equal expected replayed) eqn:E; try discriminate.
    apply equal_exact in E. now intros ->.
  Qed.
End ExpectedReceiptLocation.

(* One call per framing range. A speculative pair may fail, in which
   case its exact footer is submitted once. Its speculative next header
   might then also have to be read again. No retry loop is modeled here. *)
Section BoundedFraming.
  Variables header framing footer : nat.
  Hypothesis footer_fits : footer <= framing.
  Inductive framing_path := HeaderAndFooter | Paired | PairedThenFooter | DeleteTail.

  Definition requested_bytes path :=
    match path with
    | HeaderAndFooter => header + footer
    | Paired | PairedThenFooter => header + framing + header + footer
    | DeleteTail => header + framing
    end.

  Theorem bounded_framing_request_charge path :
    requested_bytes path <= header + framing + (header + footer).
  Proof. destruct path; cbn; lia. Qed.

  Definition calls path := match path with PairedThenFooter => 3 | _ => 2 end.

  Theorem bounded_framing_call_charge paths :
    fold_right Nat.add 0 (map calls paths) <= 3 * length paths.
  Proof. induction paths as [|[] rest IH]; cbn in *; lia. Qed.
End BoundedFraming.

(* A failed read is not a decoded selector. Positive mismatch evidence
   wins even when the other copy could not be read. *)
Section PredecessorReadEvidence.
  Inductive observation := ReadFailed | Matches | Differs.
  Inductive decision := StopWithoutFence | Fence | FollowDescriptor.

  Definition inspect_pair first second :=
    match first, second with
    | Differs, _ | _, Differs => Fence
    | Matches, Matches => FollowDescriptor
    | _, _ => StopWithoutFence
    end.

  Theorem failed_read_without_mismatch_does_not_fence a b :
    (a = ReadFailed \/ b = ReadFailed) -> a <> Differs -> b <> Differs ->
    inspect_pair a b = StopWithoutFence.
  Proof. destruct a, b; simpl; intros [H|H] A B; congruence. Qed.

  Theorem read_failure_cannot_authorize_descriptor a b :
    inspect_pair a b = FollowDescriptor -> a = Matches /\ b = Matches.
  Proof. destruct a, b; simpl; intros H; try discriminate; auto. Qed.
End PredecessorReadEvidence.

(* A prefix may include retirements that a later append could rely on.
   Failure of the durability barrier does not justify another mutation.
   Read failure, with no mismatch, is not a failed barrier. *)
Inductive checkpoint_prefix_result := PrefixDurable | PrefixSyncFailed.
Inductive checkpoint_prefix_action := VerifyPrefix | RequireReopen.

Definition after_prefix_barrier result :=
  match result with
  | PrefixDurable => VerifyPrefix
  | PrefixSyncFailed => RequireReopen
  end.

Theorem failed_prefix_barrier_cannot_verify_or_keep_writer result :
  result = PrefixSyncFailed ->
  after_prefix_barrier result = RequireReopen /\
  after_prefix_barrier result <> VerifyPrefix.
Proof. intros ->; simpl; split; congruence. Qed.

(* A short write may change a subset of its reservation. It cannot provide
   the full-frame witness, even if the bytes in that subset are correct. *)
Theorem short_copy_cannot_select expected written durable readback metadata :
  written < expected ->
  ~ selectable (advance (written =? expected) durable readback metadata).
Proof.
  intros Short Selected.
  apply selection_requires_the_whole_durable_verified_stage in Selected as [Full _].
  apply Nat.eqb_eq in Full. lia.
Qed.

Print Assumptions staging_does_not_change_predecessor.
Print Assumptions selection_requires_the_whole_durable_verified_stage.
Print Assumptions one_verified_selector_does_not_grant_append.
Print Assumptions borrowing_the_positioned_read_preserves_witness.
Print Assumptions invalid_readback_cannot_select.
Print Assumptions current_frame_quote_covers_copy_reads.
Print Assumptions current_sources_make_the_quote_exact.
Print Assumptions serial_tail_quote_covers_each_buffer.
Print Assumptions completed_inventory_control_cost.
Print Assumptions damaged_copy_spends_prepare_only.
Print Assumptions bad_inventory_cannot_spend_descriptor_or_selector_reads.
Print Assumptions bad_descriptor_cannot_spend_selector_writes.
Print Assumptions replay_fit_bounds_clean_window.
Print Assumptions replay_fit_bounds_record_count.
Print Assumptions empty_selected_window_reads_no_frames.
Print Assumptions online_follows_only_the_expected_predecessor.
Print Assumptions online_receipt_read_requires_exact_location.
Print Assumptions bounded_framing_request_charge.
Print Assumptions bounded_framing_call_charge.
Print Assumptions failed_read_without_mismatch_does_not_fence.
Print Assumptions read_failure_cannot_authorize_descriptor.
Print Assumptions short_copy_cannot_select.

(* The exception is a known short transfer to the disjoint inventory
   workspace. No prepare barrier or selecting write has started. The
   serial seal has no such retry promise. No retry inherits readback or
   changes the selected address. *)
Section PublicationSubmission.
  Inductive publication_cut := ShortInventoryStage | IncompleteStage |
    FailedPrepareBarrier | IncompleteMetadataReadback |
    UncertainSelector | BothSelectorsVerified.
  Definition publishes_live cut :=
    match cut with BothSelectorsVerified => true | _ => false end.
  Definition reopen_required cut :=
    match cut with ShortInventoryStage | BothSelectorsVerified => false | _ => true end.
  Definition finish_prepare_attempt {A : Type} (previous marked : option A) cut :=
    match cut with ShortInventoryStage => previous | _ => marked end.

  Theorem failed_publication_requires_reopen cut :
    cut <> BothSelectorsVerified -> cut <> ShortInventoryStage ->
    publishes_live cut = false /\ reopen_required cut = true.
  Proof. destruct cut; cbn; intuition. Qed.

  Theorem short_inventory_leaves_predecessor_and_attempt held stage x
      (previous marked : option (list nat)) :
    avoids held stage -> covers stage x ->
    (~ exists old, In old held /\ covers old x) /\
    publishes_live ShortInventoryStage = false /\
    reopen_required ShortInventoryStage = false /\
    finish_prepare_attempt previous marked ShortInventoryStage = previous.
  Proof.
    intros Away Covered. split.
    - exact (reserve_preserves_predecessor held stage x Away Covered).
    - repeat split.
  Qed.

  Theorem failed_prepare_barrier_keeps_fence (previous marked : option nat) :
    reopen_required FailedPrepareBarrier = true /\
    finish_prepare_attempt previous marked FailedPrepareBarrier = marked.
  Proof. repeat split. Qed.
End PublicationSubmission.

Print Assumptions failed_publication_requires_reopen.
Print Assumptions short_inventory_leaves_predecessor_and_attempt.
Print Assumptions failed_prepare_barrier_keeps_fence.

Print Assumptions failed_prefix_barrier_cannot_verify_or_keep_writer.

(* Before the prepare barrier the only changed bytes belong to the copy
   reservation. Retrying the whole copy grants no authority to that prefix. *)
Theorem short_disjoint_copy_preserves_predecessor held copy x expected written :
  avoids held copy -> covers copy x -> written < expected ->
  (~ exists old, In old held /\ covers old x) /\
  (forall durable readback metadata,
      ~ selectable (advance (written =? expected) durable readback metadata)).
Proof.
  intros Away Covered Short. split.
  - exact (reserve_preserves_predecessor held copy x Away Covered).
  - intros. now apply short_copy_cannot_select.
Qed.

Print Assumptions short_disjoint_copy_preserves_predecessor.

(* The first inventory may expense its actual aligned footprint once. The
   same debit must not be used by a successor that already has an inventory.
   A separate absolute bound carries the existing release floor and stop. *)
Definition funded_window_minimum first_inventory previous metadata :=
  if first_inventory : bool then previous - metadata else previous.

Theorem first_inventory_funded_debit first_inventory previous metadata width reserve stop grant work :
  funded_window_minimum first_inventory previous metadata <= width ->
  reserve + stop + grant + work <= width ->
  grant + work <= width - reserve - stop /\
  (if first_inventory then previous <= width + metadata else previous <= width).
Proof. unfold funded_window_minimum; destruct first_inventory; simpl; lia. Qed.

Print Assumptions first_inventory_funded_debit.

(* The blocked discard can spend a larger bounded copy only out of an
   observed predecessor-free gap. It cannot expense the inventory against
   the selected append window, the file grant, or the recovery reserve. *)
Definition rescue_copy_budget staging metadata bound :=
  Nat.min bound (staging - metadata).

Theorem rescue_preserves_budget_and_promises staging metadata bound copied
    old width reserve stop grant work :
  metadata <= staging ->
  copied <= rescue_copy_budget staging metadata bound ->
  old < width -> reserve + stop + grant + work <= width ->
  copied <= bound /\ copied + metadata <= staging /\
  old < width /\ grant + work <= width - reserve - stop.
Proof.
  unfold rescue_copy_budget. intros Meta Copy Grow Floor.
  apply Nat.min_glb_iff in Copy as [Bound Fit]. repeat split; lia.
Qed.

Print Assumptions rescue_preserves_budget_and_promises.

(* The first mirror rescue spends the same predecessor-free copy budget
   as a later rescue. A different member's staging room is not credit. *)
Definition funded_discard_rescue serial complete_mirror selected_discard omitted :=
  selected_discard && omitted && (negb serial || complete_mirror).

Theorem first_discard_rescue_requires_mirror_authority mirror discard omitted :
  funded_discard_rescue true mirror discard omitted = true ->
  mirror = true /\ discard = true /\ omitted = true.
Proof. unfold funded_discard_rescue. destruct mirror, discard, omitted; simpl; intuition. Qed.

Print Assumptions first_discard_rescue_requires_mirror_authority.

(* A recovered mirror can attempt a small-survivor move after a fresh
   projection; enlargement is not authority to borrow a peer's staging. *)
Definition funded_reopen_repack surviving bound old gain width reserve stop grant work :=
  (surviving <=? bound) && (old + gain <=? width) &&
  (reserve + stop + grant + work <=? width).

Theorem reopened_repack_carries_floor surviving bound old gain width reserve stop grant work :
  funded_reopen_repack surviving bound old gain width reserve stop grant work = true ->
  surviving <= bound /\ old + gain <= width /\ grant + work <= width - reserve - stop.
Proof.
  unfold funded_reopen_repack. repeat rewrite Bool.andb_true_iff.
  repeat rewrite Nat.leb_le. lia.
Qed.

Print Assumptions reopened_repack_carries_floor.

(* Tail selection is only a preference over already valid placements.
   Destinations carved from the clipped staging set cannot occupy the tail. *)
Theorem packed_prefix_disjoint_from_new_tail staged_first staged_end copy tail x :
  staged_first <= x -> x < staged_first + copy ->
  staged_first + copy <= staged_end -> staged_end <= tail ->
  ~ tail <= x.
Proof. lia. Qed.
Print Assumptions packed_prefix_disjoint_from_new_tail.

Definition finish_reopen allowed left right gain := allowed && left && right && (0 <? gain).

Theorem finish_reopen_requires_both_selected allowed left right gain :
  finish_reopen allowed left right gain = true ->
  left = true /\ right = true /\ 0 < gain.
Proof.
  unfold finish_reopen. repeat rewrite Bool.andb_true_iff.
  rewrite Nat.ltb_lt. intuition.
Qed.
Print Assumptions finish_reopen_requires_both_selected.

(* The intermediate append window is empty. Its stop remains part of
   the predecessor until the retaining selection is independently durable. *)
Theorem interim_stop_outside_followup_copy start stop staged_first staged_end len x :
  start < stop -> stop <= staged_first -> staged_first + len <= staged_end ->
  staged_first <= x -> x < staged_first + len -> ~ (start <= x < stop).
Proof. lia. Qed.
Print Assumptions interim_stop_outside_followup_copy.

Module ResumeRetainingTurn.
Inductive window := PrefixEmpty | TailEmpty | Other.
Definition settled x := match x with Other => false | _ => true end.
Definition prefix x := match x with PrefixEmpty => true | _ => false end.
Definition eligible a b := settled a && settled b && (prefix a || prefix b).
Definition complete x := match x with PrefixEmpty => TailEmpty | p => p end.

Theorem complete_preserves_selected_tail a b :
  eligible a b = true -> b = TailEmpty -> complete b = b.
Proof. now intros _ ->. Qed.

Theorem replay_finishes_without_history a b :
  eligible a b = true -> complete a = TailEmpty /\ complete b = TailEmpty.
Proof. now destruct a, b. Qed.

Theorem no_second_turn_once_both_tails_selected a b :
  eligible a b = true -> eligible (complete a) (complete b) = false.
Proof. now destruct a, b. Qed.

Print Assumptions complete_preserves_selected_tail.
Print Assumptions replay_finishes_without_history.
Print Assumptions no_second_turn_once_both_tails_selected.
End ResumeRetainingTurn.
