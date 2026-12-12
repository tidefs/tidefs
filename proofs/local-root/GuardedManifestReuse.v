(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lists.List.

(* The verified layout token names the full layout, not a projected window.
   Guard continuity includes the owner, dataset, inode, and current mapping.
   Neither cached bytes nor equal offsets establish continuity. *)
Section Read.
  Context {Layout Reply : Type}.
  Variable read_selected : Layout -> Reply.

  Definition guarded_fallback (same_guard : bool) (loaded current : Layout) :=
    read_selected (if same_guard then loaded else current).

  Theorem fallback_matches_a_fresh_read held loaded current :
    (held = true -> loaded = current) ->
    guarded_fallback held loaded current = read_selected current.
  Proof. destruct held; simpl; auto. intros Equal. now rewrite Equal. Qed.

  Theorem fallback_after_unlock_ignores_the_prior_layout loaded current :
    guarded_fallback false loaded current = read_selected current.
  Proof. reflexivity. Qed.
End Read.

Section Write.
  Context {Layout : Type}.

  (* Match the mount's dirty image, the immutable version and its exact
     live payload/receipt birth. A changed birth takes the guarded read. *)
  Definition seal_predecessor current_image same_version same_birth checked (loaded fresh : Layout) :=
    if (current_image && same_version && same_birth && checked)%bool then loaded else fresh.

  Theorem retained_write_layout_matches_a_fresh_read current_image version birth checked loaded fresh :
    (current_image = true -> version = true -> birth = true -> checked = true -> loaded = fresh) ->
    seal_predecessor current_image version birth checked loaded fresh = fresh.
  Proof. destruct current_image, version, birth, checked; cbn; auto. Qed.

  (* Speculation supplies only the manifest. Dirty ranges and available space
     are inputs from the owner after any admission commit, never from capture. *)
  Theorem overwrite_admission_uses_live_ranges_and_space
      (admit : Layout -> nat -> nat -> bool) live_ranges live_space
      current_image version birth checked loaded fresh :
    (current_image = true -> version = true -> birth = true -> checked = true -> loaded = fresh) ->
    admit (seal_predecessor current_image version birth checked loaded fresh) live_ranges live_space =
    admit fresh live_ranges live_space.
  Proof. intros Same. now rewrite (retained_write_layout_matches_a_fresh_read _ _ _ _ _ _ Same). Qed.

  (* An append captures a layout, not an offset. Only live EOF and live
     space can price or place the request; stale speculation cannot move it. *)
  Theorem append_admission_uses_live_eof
      (append : Layout -> nat -> nat -> nat -> bool) live_eof request_len live_space
      current_image version birth checked loaded fresh :
    (current_image = true -> version = true -> birth = true -> checked = true -> loaded = fresh) ->
    append (seal_predecessor current_image version birth checked loaded fresh)
      live_eof request_len live_space = append fresh live_eof request_len live_space.
  Proof. intros Same. now rewrite (retained_write_layout_matches_a_fresh_read _ _ _ _ _ _ Same). Qed.

  Definition small_append_layout clean fits version birth checked loaded fresh :=
    seal_predecessor (clean && fits)%bool version birth checked loaded fresh.

  Theorem small_append_crossing_live_chunk_uses_fresh_layout
      clean version birth checked loaded fresh :
    small_append_layout clean false version birth checked loaded fresh = fresh.
  Proof. destruct clean; reflexivity. Qed.

  Theorem positioned_gap_admission_uses_live_eof_and_space
      (admit : Layout -> nat -> nat -> nat -> bool) live_eof offset live_space
      current_image version birth checked loaded fresh :
    (current_image = true -> version = true -> birth = true -> checked = true -> loaded = fresh) ->
    admit (seal_predecessor current_image version birth checked loaded fresh)
      (offset - live_eof) offset live_space = admit fresh (offset - live_eof) offset live_space.
  Proof. intros Same. now rewrite (retained_write_layout_matches_a_fresh_read _ _ _ _ _ _ Same). Qed.

  (* A pre-existing dirty append is not part of the captured manifest.
     Its ranges still enter admission from the current guarded buffer. *)
  Theorem buffered_append_uses_live_dirty_ranges
      (admit : Layout -> nat -> nat -> nat -> bool) live_eof live_dirty live_space
      current_base version birth checked loaded fresh :
    (current_base = true -> version = true -> birth = true -> checked = true -> loaded = fresh) ->
    admit (seal_predecessor current_base version birth checked loaded fresh)
      live_eof live_dirty live_space = admit fresh live_eof live_dirty live_space.
  Proof. intros Same. now rewrite (retained_write_layout_matches_a_fresh_read _ _ _ _ _ _ Same). Qed.

  Theorem sparse_query_uses_live_ranges
      {Reply : Type} (query : Layout -> nat -> Reply) live_dirty
      clean version birth checked loaded fresh :
    (clean = true -> version = true -> birth = true -> checked = true -> loaded = fresh) ->
    query (seal_predecessor clean version birth checked loaded fresh) live_dirty =
    query fresh live_dirty.
  Proof. intros Same. now rewrite (retained_write_layout_matches_a_fresh_read _ _ _ _ _ _ Same). Qed.

  Theorem retired_write_layout_takes_guarded_read image version checked loaded fresh :
    seal_predecessor image version false checked loaded fresh = fresh.
  Proof. destruct image, version; reflexivity. Qed.

  Theorem unread_write_layout_takes_guarded_read image version birth loaded fresh :
    seal_predecessor image version birth false loaded fresh = fresh.
  Proof. destruct image, version, birth; reflexivity. Qed.

  (* After the first read, the owner selects the current dirty extents anew.
     That read supplies a layout only for the same base and live birth. *)
  Definition select_write_base same_base same_birth (verified : option Layout) :=
    if (same_base && same_birth)%bool then verified else None.

  Theorem first_manifest_requires_verified_current_base base birth verified loaded :
    select_write_base base birth verified = Some loaded ->
    base = true /\ birth = true /\ verified = Some loaded.
  Proof. destruct base, birth; cbn; intuition discriminate. Qed.

  Definition verify_pinned_manifest receipt_ok payload_ok (layout : Layout) :=
    if (receipt_ok && payload_ok)%bool then Some layout else None.

  Theorem indexed_pair_without_io_cannot_authorize_layout base birth receipt_ok payload_ok layout :
    select_write_base base birth (verify_pinned_manifest receipt_ok payload_ok layout) = Some layout ->
    base = true /\ birth = true /\ receipt_ok = true /\ payload_ok = true.
  Proof. destruct base, birth, receipt_ok, payload_ok; cbn; intuition discriminate. Qed.

  Theorem changed_second_receipt_requires_guarded_layout image version birth payload_ok loaded fresh :
    seal_predecessor image version birth (false && payload_ok)%bool loaded fresh = fresh.
  Proof. apply unread_write_layout_takes_guarded_read. Qed.

  Theorem chunk_receipt_must_match_manifest image birth generation length checked loaded fresh :
    generation = false \/ length = false ->
    seal_predecessor image true birth (generation && length && checked)%bool loaded fresh = fresh.
  Proof.
    intros [Mismatch | Mismatch]; rewrite Mismatch;
      destruct generation; apply unread_write_layout_takes_guarded_read.
  Qed.
  (* Full replacement chunks use only the request bytes. A detached manifest
     supplies the inherited layout only while its separate witness is current. *)
  Theorem aligned_replacement_keeps_guarded_layout image version birth checked loaded fresh :
    (image = true -> version = true -> birth = true -> checked = true -> loaded = fresh) ->
    seal_predecessor image version birth checked loaded fresh = fresh.
  Proof. apply retained_write_layout_matches_a_fresh_read. Qed.

  Theorem aligned_growth_cannot_inherit_a_different_base image birth checked loaded fresh :
    seal_predecessor image false birth checked loaded fresh = fresh.
  Proof. destruct image; reflexivity. Qed.

  Theorem aligned_resize_needs_second_observation image version birth checked loaded fresh :
    checked = false \/ birth = false ->
    seal_predecessor image version birth checked loaded fresh = fresh.
  Proof. destruct image, version, birth, checked; cbn; intuition discriminate. Qed.

  Theorem allocation_growth_uses_live_reservation
      {Outcome : Type} (reserve_and_grow : Layout -> nat -> nat -> Outcome)
      live_unwritten live_quota clean version birth checked loaded fresh :
    (clean = true -> version = true -> birth = true -> checked = true -> loaded = fresh) ->
    reserve_and_grow (seal_predecessor clean version birth checked loaded fresh)
      live_unwritten live_quota = reserve_and_grow fresh live_unwritten live_quota.
  Proof. intros Same. now rewrite (retained_write_layout_matches_a_fresh_read _ _ _ _ _ _ Same). Qed.

  Theorem keep_size_allocation_uses_live_reservation
      {Outcome : Type} (reserve : Layout -> nat -> nat -> nat -> Outcome)
      live_eof live_unwritten live_quota clean version birth checked loaded fresh :
    (clean = true -> version = true -> birth = true -> checked = true -> loaded = fresh) ->
    reserve (seal_predecessor clean version birth checked loaded fresh)
      live_eof live_unwritten live_quota = reserve fresh live_eof live_unwritten live_quota.
  Proof. intros Same. now rewrite (retained_write_layout_matches_a_fresh_read _ _ _ _ _ _ Same). Qed.

  Definition tail_rewrite_needed changes_size short_tail := (changes_size && short_tail)%bool.

  Theorem keep_size_preserves_short_tail_without_rewrite short_tail :
    tail_rewrite_needed false short_tail = false.
  Proof. reflexivity. Qed.

  (* Detaching the growth read does not detach the following zero-range step.
     In particular, a failed growth must not start reserving the range. *)
  Theorem zero_after_growth_uses_the_guarded_result
      {State Outcome : Type} (grow : Layout -> option State) (zero : State -> Outcome)
      eligible version birth checked loaded fresh :
    (eligible = true -> version = true -> birth = true -> checked = true -> loaded = fresh) ->
    option_map zero (grow (seal_predecessor eligible version birth checked loaded fresh)) =
    option_map zero (grow fresh).
  Proof. intros Same. now rewrite (retained_write_layout_matches_a_fresh_read _ _ _ _ _ _ Same). Qed.

  (* A punch needing no old chunk bytes may use the checked layout. The guarded
     writer still determines the effective range from the current file. *)
  Definition punch_layout aligned image version birth checked loaded fresh :=
    seal_predecessor image version birth (aligned && checked)%bool loaded fresh.

  Theorem punch_layout_matches_guarded aligned image version birth checked loaded fresh :
    (aligned = true -> image = true -> version = true -> birth = true -> checked = true -> loaded = fresh) ->
    punch_layout aligned image version birth checked loaded fresh = fresh.
  Proof. destruct aligned, image, version, birth, checked; cbn; auto. Qed.

  (* The guarded operation uses the same predecessor for its data check
     and whole-chunk rewrite, with current extent accounting. *)
  Theorem zero_range_layout_matches_guarded
      {Outcome : Type} (apply_zero : Layout -> nat -> Outcome) live_extents
      whole image version birth checked loaded fresh :
    (whole = true -> image = true -> version = true -> birth = true -> checked = true -> loaded = fresh) ->
    apply_zero (punch_layout whole image version birth checked loaded fresh) live_extents =
    apply_zero fresh live_extents.
  Proof. intros Same. now rewrite (punch_layout_matches_guarded _ _ _ _ _ _ _ Same). Qed.

  Definition punch_edge single current_parent current_row verified loaded fresh :=
    seal_predecessor single current_parent current_row verified loaded fresh.

  Theorem punch_edge_requires_live_parent_and_row single parent row verified loaded fresh :
    (parent = false \/ row = false \/ verified = false) ->
    punch_edge single parent row verified loaded fresh = fresh.
  Proof. destruct single, parent, row, verified; cbn; intuition discriminate. Qed.

  Theorem punch_pair_refuses_either_stale_edge eligible parent left right verified loaded fresh :
    (left = false \/ right = false) ->
    punch_edge eligible parent (left && right)%bool verified loaded fresh = fresh.
  Proof.
    intros [H | H]; apply punch_edge_requires_live_parent_and_row;
      right; left; rewrite H; destruct left; reflexivity.
  Qed.

  Theorem partial_zero_matches_guarded
      {Outcome : Type} (apply_zero : Layout -> nat -> Outcome) live_extents
      eligible parent left right verified loaded fresh :
    (eligible = true -> parent = true -> left = true -> right = true ->
      verified = true -> loaded = fresh) ->
    apply_zero (punch_edge eligible parent (left && right)%bool verified loaded fresh) live_extents =
    apply_zero fresh live_extents.
  Proof.
    unfold punch_edge, seal_predecessor.
    destruct eligible, parent, left, right, verified; cbn; intros Same;
      try reflexivity; now rewrite (Same eq_refl eq_refl eq_refl eq_refl eq_refl).
  Qed.

  Definition effective_punch_length eof offset length := Nat.min (eof - offset) length.

  Theorem clipped_punch_reuses_only_current_range captured_eof live_eof offset length :
    (captured_eof =? live_eof) = true ->
    effective_punch_length captured_eof offset length = effective_punch_length live_eof offset length.
  Proof. now rewrite Nat.eqb_eq; intros ->. Qed.

  Theorem punch_through_eof_leaves_no_right_bytes eof chunk_stop offset length byte :
    offset + effective_punch_length eof offset length = eof ->
    eof <= chunk_stop ->
    byte < Nat.min chunk_stop eof ->
    byte < offset + effective_punch_length eof offset length.
  Proof. intros End Bound H. rewrite End. now rewrite Nat.min_r in H by exact Bound. Qed.

  Theorem missing_empty_manifest_uses_guarded_lookup image version (fresh : Layout) :
    select_write_base version false None = @None Layout /\
    seal_predecessor image version false false fresh fresh = fresh.
  Proof. split; [destruct version; reflexivity | apply retired_write_layout_takes_guarded_read]. Qed.
  Definition manifest_fits (body receipt limit : nat) :=
    (body <=? limit) && (receipt <=? 4096).

  Theorem bounded_manifest_selection_keeps_receipt_cap body receipt limit :
    manifest_fits body receipt limit = true -> body <= limit /\ receipt <= 4096.
  Proof. unfold manifest_fits. rewrite andb_true_iff, !Nat.leb_le. auto. Qed.
End Write.

Section ShrinkTail.
  Context {Bytes : Type}.
  Variable prefix : nat -> Bytes -> Bytes.

  (* Detachment supplies one decoded row, not permission to change EOF.
     Both the manifest's exact row and its physical birth must still match. *)
  Definition shrink_tail same_row same_birth (verified : option Bytes) fresh len :=
    prefix len (if (same_row && same_birth)%bool then
                  match verified with Some bytes => bytes | None => fresh end
                else fresh).

  Theorem shrink_tail_matches_guarded row birth verified fresh len :
    (forall bytes, row = true -> birth = true -> verified = Some bytes -> bytes = fresh) ->
    shrink_tail row birth verified fresh len = prefix len fresh.
  Proof. destruct row, birth, verified; cbn; auto. intros Equal. now rewrite (Equal b). Qed.

  Theorem shrink_tail_replaced_birth row verified fresh len :
    shrink_tail row false verified fresh len = prefix len fresh.
  Proof. destruct row; reflexivity. Qed.
End ShrinkTail.

Section GrowTail.
  Variable zero_extend : nat -> nat -> list nat -> list nat.

  (* Reuse the same decoded row only at its current birth. The requested
     length and original encoded length still govern zero padding. *)
  Definition grow_tail same_row same_birth (verified : option (list nat)) fresh old_len new_len :=
    zero_extend old_len new_len
      (if (same_row && same_birth)%bool then
         match verified with Some bytes => bytes | None => fresh end
       else fresh).

  Theorem grow_tail_matches_guarded row birth verified fresh old_len new_len :
    (forall bytes, row = true -> birth = true -> verified = Some bytes -> bytes = fresh) ->
    grow_tail row birth verified fresh old_len new_len = zero_extend old_len new_len fresh.
  Proof. destruct row, birth, verified; cbn; auto. intros Equal. now rewrite (Equal l). Qed.
End GrowTail.

Section WarmResizeBatch.
  Context {Layout Tail : Type}.

  Definition verify_warm_resize (confirmed : bool) (layout : Layout) (tail : option Tail) :=
    match confirmed, tail with
    | true, Some bytes => Some (layout, bytes)
    | _, _ => None
    end.

  Theorem warm_resize_batch_requires_both_observations confirmed layout tail result :
    verify_warm_resize confirmed layout tail = Some result ->
    confirmed = true /\ tail = Some (snd result) /\ layout = fst result.
  Proof. destruct confirmed, tail; cbn; try discriminate. intros H. now inversion H. Qed.
End WarmResizeBatch.

Section ColdAllocation.
  Context {Allocation : Type}.

  (* No old row is exempted by a resize, including rows removed by shrink.
     Detached verification is advisory until every current birth matches. *)
  Definition select_cold_allocation manifest births (checked : option Allocation) :=
    if (manifest && forallb (fun b => b) births)%bool then checked else None.

  Theorem cold_allocation_requires_all_births manifest births checked allocation :
    select_cold_allocation manifest births checked = Some allocation ->
    manifest = true /\ (forall b, List.In b births -> b = true) /\ checked = Some allocation.
  Proof.
    unfold select_cold_allocation. destruct manifest; simpl; try discriminate.
    destruct (forallb (fun b => b) births) eqn:All; try discriminate.
    intro E. split; [reflexivity|]. split; [exact (proj1 (forallb_forall _ _) All)|exact E].
  Qed.
  Theorem cold_allocation_stale_row_refuses manifest births checked :
    List.In false births -> select_cold_allocation manifest births checked = None.
  Proof.
    intros Stale. unfold select_cold_allocation.
    destruct manifest; simpl; [|reflexivity].
    destruct (forallb (fun b => b) births) eqn:All; [|reflexivity].
    apply (proj1 (forallb_forall _ _) All) in Stale. discriminate.
  Qed.
  Definition cold_resize_seal manifest births (confirmed : bool) (checked : option Allocation) :=
    if confirmed then select_cold_allocation manifest births checked else None.

  Theorem cold_resize_seal_requires_confirmation manifest births confirmed checked allocation :
    cold_resize_seal manifest births confirmed checked = Some allocation ->
    confirmed = true /\ manifest = true /\ (forall b, List.In b births -> b = true).
  Proof.
    destruct confirmed; cbn; try discriminate.
    intros H. apply cold_allocation_requires_all_births in H.
    intuition.
  Qed.
End ColdAllocation.
