(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.

(* The image token denotes one immutable dirty-buffer allocation, not an
   inode revision that might be reused following rollback. The policy token
   denotes the codec inputs; the base is the selected predecessor version. *)
Record image_stamp := Stamp {
  incarnation : nat;
  inode : nat;
  base : nat;
  version : nat;
  buffer_token : nat;
  policy : nat;
}.

Definition stamp_eq (a b : image_stamp) : {a = b} + {a <> b}.
Proof. decide equality; apply Nat.eq_dec. Defined.

Section Preparation.
Context {Payload : Type}.
Variable encode : image_stamp -> Payload.

Definition root := nat -> option Payload.

(* A ready image has no Pool root, placement reservation, or receipt to
   replay. Only a later, serialized publication can change the root. *)
Record ready_image := Ready {
  captured : image_stamp;
  payload : Payload;
}.

Definition prepare captured := Ready captured (encode captured).

Definition publish (ready : ready_image) (current : image_stamp)
    (sealed : bool) (prior : root) : root :=
  if stamp_eq ready.(captured) current then
    if sealed then
      fun dataset => if Nat.eqb dataset current.(incarnation)
        then Some ready.(payload) else prior dataset
    else prior
  else prior.

Theorem stale_image_cannot_publish captured current sealed prior :
  captured <> current -> publish (prepare captured) current sealed prior = prior.
Proof. intros. unfold publish, prepare; cbn. destruct (stamp_eq captured current); congruence. Qed.

Theorem no_ack_from_preparation_or_failed_seal captured current prior :
  publish (prepare captured) current false prior = prior.
Proof. unfold publish, prepare; cbn. now destruct (stamp_eq captured current). Qed.

Theorem ready_write_composes_with_latest_disjoint_root captured sealed prior dataset :
  dataset <> captured.(incarnation) ->
  publish (prepare captured) captured sealed prior dataset = prior dataset.
Proof.
  intro H. unfold publish, prepare; cbn. destruct (stamp_eq captured captured); [|congruence].
  destruct sealed; [|reflexivity]. apply Nat.eqb_neq in H. now rewrite H.
Qed.
End Preparation.

(* One bounded image per lane. A saturated lane waits before pinning another
   image and with no claim on the Pool publisher. *)
Inductive lane := Primary | Attached.
Record occupied := Credits { primary : bool; attached : bool }.

Definition reserve (l : lane) (credits : occupied) : option occupied :=
  match l with
  | Primary => if primary credits then None else Some (Credits true (attached credits))
  | Attached => if attached credits then None else Some (Credits (primary credits) true)
  end.

Theorem primary_can_prepare_while_attached_is_unready :
  reserve Primary (Credits false true) = Some (Credits true true).
Proof. reflexivity. Qed.

Theorem attached_can_prepare_while_primary_is_unready :
  reserve Attached (Credits true false) = Some (Credits true true).
Proof. reflexivity. Qed.

Theorem a_second_image_in_the_same_lane_waits l before after :
  reserve l before = Some after -> reserve l after = None.
Proof. destruct l, before as [p a], p, a; cbn; intros H; inversion H; reflexivity. Qed.

(* A ticket is issued before yielding the Pool, and a release serves exactly
   the next ticket, even if its owner has not resumed. No scheduler fairness
   is assumed for exclusion; eventual progress needs the head to run. *)
Definition served (head ticket : nat) : bool := Nat.eqb head ticket.

Theorem release_grants_only_the_oldest_waiter holder newer :
  S holder < newer ->
  served (S holder) (S holder) = true /\ served (S holder) newer = false.
Proof.
  intro H. split; unfold served.
  - apply Nat.eqb_refl.
  - apply Nat.eqb_neq. intro E. rewrite <- E in H. exact (Nat.lt_irrefl _ H).
Qed.

(* Only the head can take a free credit. Issuing a ticket does not pin an
   image. Releasing a credit does not allow newer tickets to skip the head. *)
Definition admit_credit (limit head held ticket : nat) : option (nat * nat) :=
  if served head ticket && (held <? limit) then Some (S head, S held) else None.

Theorem two_attached_images_leave_primary_reserved head :
  admit_credit 2 head 1 head = Some (S head, 2) /\
  admit_credit 2 head 2 head = None /\
  admit_credit 1 head 0 head = Some (S head, 1).
Proof. unfold admit_credit, served. now rewrite Nat.eqb_refl. Qed.

Theorem ready_credit_respects_bound_and_ticket limit head held ticket head' held' :
  admit_credit limit head held ticket = Some (head', held') ->
  ticket = head /\ head' = S head /\ held' <= limit.
Proof.
  unfold admit_credit, served. destruct (Nat.eqb head ticket) eqn:E;
    destruct (held <? limit) eqn:H; cbn; try discriminate.
  intro granted. inversion granted; subst.
  apply Nat.eqb_eq in E. apply Nat.ltb_lt in H. auto.
Qed.

(* A single dirty extent in a new file supplies its covered bytes. The
   unwritten prefix of an empty predecessor is not copied from the device. *)
Definition sparse_byte (start : nat) (write : nat -> nat) (offset : nat) :=
  if offset <? start then 0 else write (offset - start).

Theorem sparse_prefix_is_zero start write offset :
  offset < start -> sparse_byte start write offset = 0.
Proof. intro H. apply Nat.ltb_lt in H. unfold sparse_byte. now rewrite H. Qed.

Theorem sparse_payload_uses_captured_bytes start write offset :
  start <= offset -> sparse_byte start write offset = write (offset - start).
Proof. intro H. apply Nat.ltb_ge in H. unfold sparse_byte. now rewrite H. Qed.

(* The two extents cover disjoint byte ranges on an empty predecessor.
   A missing chunk or an untouched byte inside a chunk represents zero. *)
Definition two_extent_byte (first_end second_start : nat)
    (first second : nat -> nat) (offset : nat) :=
  if offset <? first_end then first offset else sparse_byte second_start second offset.

Theorem two_extent_keeps_exact_payload_and_hole first_end second_start first second offset :
  (offset < first_end -> two_extent_byte first_end second_start first second offset = first offset) /\
  (first_end <= offset < second_start -> two_extent_byte first_end second_start first second offset = 0) /\
  (first_end <= second_start -> second_start <= offset ->
   two_extent_byte first_end second_start first second offset = second (offset - second_start)).
Proof.
  unfold two_extent_byte. destruct (offset <? first_end) eqn:E.
  - apply Nat.ltb_lt in E. repeat split; intros; auto; exfalso; lia.
  - apply Nat.ltb_ge in E. repeat split; intros.
    + exfalso; lia.
    + apply sparse_prefix_is_zero. lia.
    + now apply sparse_payload_uses_captured_bytes.
Qed.

(* Two slices in one chunk are assembled into one image. Its relative
   offsets must reconstruct exactly the same bytes as the file image. *)
Theorem shared_sparse_chunk_matches_image chunk_start first_end second_start first second offset :
  chunk_start <= first_end -> first_end <= second_start ->
  two_extent_byte (first_end - chunk_start) (second_start - chunk_start)
    (fun local => first (chunk_start + local)) second offset =
  two_extent_byte first_end second_start first second (chunk_start + offset).
Proof.
  intros Hstart Hgap. unfold two_extent_byte, sparse_byte.
  destruct (offset <? first_end - chunk_start) eqn:E;
    destruct (chunk_start + offset <? first_end) eqn:F;
    try (apply Nat.ltb_lt in E; apply Nat.ltb_ge in F; lia);
    try (apply Nat.ltb_ge in E; apply Nat.ltb_lt in F; lia).
  - reflexivity.
  - destruct (offset <? second_start - chunk_start) eqn:G;
      destruct (chunk_start + offset <? second_start) eqn:J;
      try reflexivity;
      try (apply Nat.ltb_lt in G; apply Nat.ltb_ge in J; lia);
      try (apply Nat.ltb_ge in G; apply Nat.ltb_lt in J; lia).
    f_equal. lia.
Qed.

(* Slices are disjoint and ordered, so traversing the chunks changes only
   coordinates, not precedence. Bytes with no covering slice stay zero. *)
Record sparse_extent := Extent {
  extent_start : nat;
  extent_end : nat;
  extent_payload : nat -> nat;
}.

Definition slice_byte (e : sparse_extent) (offset : nat) : option nat :=
  if (extent_start e <=? offset) && (offset <? extent_end e)
  then Some (extent_payload e (offset - extent_start e)) else None.

Definition clip_to_chunk (base : nat) (e : sparse_extent) : sparse_extent :=
  Extent (extent_start e - base) (extent_end e - base)
    (fun local => extent_payload e (local + (base - extent_start e))).

Lemma clipped_extent_recovers_exact_byte base e offset :
  slice_byte (clip_to_chunk base e) offset = slice_byte e (base + offset).
Proof.
  destruct e as [start stop bytes]. unfold slice_byte, clip_to_chunk; cbn.
  assert (A : (start - base <=? offset) = (start <=? base + offset)).
  { destruct (start - base <=? offset) eqn:E, (start <=? base + offset) eqn:F;
      try reflexivity; apply Nat.leb_le in E || apply Nat.leb_gt in E;
      apply Nat.leb_le in F || apply Nat.leb_gt in F; lia. }
  assert (B : (offset <? stop - base) = (base + offset <? stop)).
  { destruct (offset <? stop - base) eqn:E, (base + offset <? stop) eqn:F;
      try reflexivity; apply Nat.ltb_lt in E || apply Nat.ltb_ge in E;
      apply Nat.ltb_lt in F || apply Nat.ltb_ge in F; lia. }
  change ((if (start - base <=? offset) && (offset <? stop - base)
    then Some (bytes (offset - (start - base) + (base - start))) else None) =
    (if (start <=? base + offset) && (base + offset <? stop)
    then Some (bytes (base + offset - start)) else None)).
  rewrite A, B. destruct ((start <=? base + offset) && (base + offset <? stop)) eqn:H;
    try reflexivity. apply andb_true_iff in H as [H _]. apply Nat.leb_le in H.
  f_equal. f_equal. lia.
Qed.

Fixpoint sparse_image_byte (extents : list sparse_extent) (offset : nat) : nat :=
  match extents with
  | nil => 0
  | cons e rest => match slice_byte e offset with
    | Some b => b
    | None => sparse_image_byte rest offset
    end
  end.

Theorem fragmented_sparse_chunk_matches_image base extents offset :
  sparse_image_byte (map (clip_to_chunk base) extents) offset =
  sparse_image_byte extents (base + offset).
Proof.
  induction extents as [|e rest IH]; cbn; [reflexivity|].
  now rewrite clipped_extent_recovers_exact_byte, IH.
Qed.

Definition overwritten_byte (size : nat) (old replacement : nat -> nat) offset :=
  if offset <? size then replacement offset else old offset.

(* The predecessor is still authenticated at publication. No predecessor
   payload contributes when the exact captured extent covers the full file. *)
Theorem complete_overwrite_is_base_independent size old replacement chunk_start offset :
  chunk_start + offset < size ->
  overwritten_byte size old replacement (chunk_start + offset) =
  replacement (chunk_start + offset).
Proof.
  intro H. apply Nat.ltb_lt in H. unfold overwritten_byte. now rewrite H.
Qed.

(* An overwrite encodes its zero payload speculatively; only the
   authenticated predecessor can decide whether to retain that encoding. *)
Definition select_overwrite_chunk {Ref} (zero prior_allocated : bool) (ready : Ref) :=
  if zero && negb prior_allocated then None else Some ready.

Theorem zero_overwrite_preserves_predecessor_allocation {Ref} (ready : Ref) allocated :
  select_overwrite_chunk true allocated ready = if allocated then Some ready else None.
Proof. now destruct allocated. Qed.

Theorem nonzero_overwrite_materializes {Ref} (ready : Ref) allocated :
  select_overwrite_chunk false allocated ready = Some ready.
Proof. reflexivity. Qed.

(* One whole logical chunk is replaced. Every other row, including a hole,
   retains its exact predecessor reference. The dirty pin/selected base
   and successful seal obligations remain those of [publish]. *)
Definition merge_chunk {Ref : Type} replaced (ready : Ref) (prior : nat -> Ref) index :=
  if Nat.eqb index replaced then ready else prior index.

Theorem aligned_overwrite_selects_only_replaced_chunk {Ref} replaced (ready : Ref) prior index :
  merge_chunk replaced ready prior replaced = ready /\
  (index <> replaced -> merge_chunk replaced ready prior index = prior index).
Proof.
  unfold merge_chunk. split; [now rewrite Nat.eqb_refl|].
  intro H. apply Nat.eqb_neq in H. now rewrite H.
Qed.

(* Preparation charges touched chunk windows, not the file's logical span.
   A sparse write into an empty base uses the same accounting as growth. *)
Definition file_preparation_charge (windows : list (nat * nat)) :=
  fold_right (fun '(start, stop) total => stop - start + total) 0 windows.

Theorem sparse_empty_base_credit_ignores_leading_hole start stop gap :
  file_preparation_charge ((start + gap, stop + gap) :: nil) =
  file_preparation_charge ((start, stop) :: nil).
Proof. simpl; lia. Qed.

Theorem whole_large_file_exceeds_preparation_credit size limit :
  limit <= size -> limit <= file_preparation_charge ((0, size) :: nil).
Proof. simpl; lia. Qed.

Definition merge_aligned_chunks {Ref : Type} (ready : list (nat * Ref)) (prior : nat -> Ref) :=
  fold_right (fun row rest => merge_chunk (fst row) (snd row) rest) prior ready.

Theorem aligned_batch_retains_untouched_reference {Ref} (ready : list (nat * Ref)) prior index :
  ~ In index (map fst ready) -> merge_aligned_chunks ready prior index = prior index.
Proof.
  induction ready as [|[replaced ref] rest IH]; cbn; [reflexivity|].
  intro untouched.
  change (merge_chunk replaced ref (merge_aligned_chunks rest prior) index = prior index).
  assert (different : index <> replaced) by (intro same; apply untouched; left; symmetry; exact same).
  rewrite (proj2 (aligned_overwrite_selects_only_replaced_chunk
    replaced ref (merge_aligned_chunks rest prior) index) different).
  apply IH. tauto.
Qed.

(* The final chunk can be shorter than its grain. Starting the patch at
   the aligned boundary and ending it at EOF supplies every visible byte. *)
Definition overwrite_range_byte (start stop : nat) (prior patch : nat -> nat) index :=
  if (start <=? index) && (index <? stop) then patch (index - start) else prior index.

Theorem short_tail_uses_only_captured_bytes start eof offset prior patch :
  offset < eof - start ->
  overwrite_range_byte start eof prior patch (start + offset) = patch offset.
Proof.
  intro H. unfold overwrite_range_byte.
  assert (A : (start <=? start + offset) = true) by (apply Nat.leb_le; lia).
  assert (B : (start + offset <? eof) = true) by (apply Nat.ltb_lt; lia).
  rewrite A, B. cbn. f_equal. lia.
Qed.

(* With EOF at a grain boundary, the first appended chunk and every
   later chunk are disjoint from all previously visible bytes. *)
Theorem aligned_append_preserves_old_chunk grain chunks appended index offset prior patch :
  index < chunks -> offset < grain ->
  overwrite_range_byte (chunks * grain) (chunks * grain + appended)
    prior patch (index * grain + offset) = prior (index * grain + offset).
Proof.
  intros Hindex Hoffset. unfold overwrite_range_byte.
  assert (H : (chunks * grain <=? index * grain + offset) = false).
  { apply Nat.leb_gt. assert ((index + 1) * grain <= chunks * grain) by
      (apply Nat.mul_le_mono_r; lia). nia. }
  now rewrite H.
Qed.

(* The selected layout has no rows past its aligned EOF. A sparse suffix
   supplies only rows at or after its first dirty chunk. *)
Theorem aligned_sparse_extension_preserves_gap {Ref} (ready : list (nat * option Ref))
    prior old_eof first_dirty index :
  old_eof <= index < first_dirty ->
  (forall i, old_eof <= i -> prior i = None) ->
  (forall i, In i (map fst ready) -> first_dirty <= i) ->
  merge_aligned_chunks ready prior index = None.
Proof.
  intros [Hend Hgap] Hold Hready.
  rewrite aligned_batch_retains_untouched_reference.
  - now apply Hold.
  - intro H. apply Hready in H. lia.
Qed.

(* Internal gaps between dirty extents have no prepared row and lie
   beyond the selected predecessor's last chunk. *)
Theorem aligned_sparse_extension_preserves_internal_gap {Ref}
    (ready : list (nat * option Ref)) prior old_eof index :
  old_eof <= index ->
  (forall i, old_eof <= i -> prior i = None) ->
  ~ In index (map fst ready) ->
  merge_aligned_chunks ready prior index = None.
Proof.
  intros Hgap Hold Hnot.
  rewrite aligned_batch_retains_untouched_reference by exact Hnot.
  now apply Hold.
Qed.

(* When the predecessor ends at a chunk boundary, growing the file does
   not change the length of any retained chunk. The same merge can replace
   old rows and add new ones; untouched old rows and holes are unchanged. *)
Theorem aligned_mixed_growth_retains_old_refs_and_holes {Ref}
    (ready : list (nat * option Ref)) prior old_eof index :
  ~ In index (map fst ready) ->
  (forall i, old_eof <= i -> prior i = None) ->
  merge_aligned_chunks ready prior index =
    if index <? old_eof then prior index else None.
Proof.
  intros Hnot Hold.
  rewrite aligned_batch_retains_untouched_reference by exact Hnot.
  destruct (index <? old_eof) eqn:H; [reflexivity|].
  apply Nat.ltb_ge in H. now apply Hold.
Qed.

(* The only predecessor row whose length can grow is the short tail.
   The complete replacement extent starts no later than its boundary
   and reaches its new end (the next boundary or the new EOF). *)
Theorem expanded_tail_uses_only_captured_bytes start tail_start tail_end stop offset prior patch :
  start <= tail_start -> tail_end <= stop -> offset < tail_end - tail_start ->
  overwrite_range_byte start stop prior patch (tail_start + offset) =
    patch (tail_start + offset - start).
Proof.
  intros Hstart Hstop Hoffset. unfold overwrite_range_byte.
  assert (A : (start <=? tail_start + offset) = true) by (apply Nat.leb_le; lia).
  assert (B : (tail_start + offset <? stop) = true) by (apply Nat.ltb_lt; lia).
  now rewrite A, B.
Qed.

(* The first touched chunk lies entirely beyond the predecessor EOF.
   Its unwritten prefix is zero, and its visible suffix is the patch. *)
Theorem sparse_suffix_prepares_visible_chunk old_eof chunk_start start stop prior patch index :
  old_eof <= chunk_start -> chunk_start <= index < stop ->
  (forall i, old_eof <= i -> prior i = 0) ->
  overwrite_range_byte start stop prior patch index =
    if index <? start then 0 else patch (index - start).
Proof.
  intros Hbase [Hstart Hend] Hhole. unfold overwrite_range_byte.
  destruct (index <? start) eqn:H.
  - apply Nat.ltb_lt in H.
    assert (A : (start <=? index) = false) by (apply Nat.leb_gt; lia).
    rewrite A. cbn. apply Hhole. lia.
  - apply Nat.ltb_ge in H.
    assert (A : (start <=? index) = true) by (apply Nat.leb_le; lia).
    assert (B : (index <? stop) = true) by (apply Nat.ltb_lt; lia).
    now rewrite A, B.
Qed.

(* Separate dirty slices may share a wholly new chunk. Overlaying both on
   zeros gives the same visible bytes as overlaying both on the predecessor. *)
Theorem shared_new_chunk_uses_only_captured_bytes old_eof index a b c d prior p q :
  old_eof <= index -> (forall i, old_eof <= i -> prior i = 0) ->
  overwrite_range_byte c d (overwrite_range_byte a b prior p) q index =
  overwrite_range_byte c d (overwrite_range_byte a b (fun _ => 0) p) q index.
Proof.
  intros Hindex Hzero. unfold overwrite_range_byte.
  destruct ((c <=? index) && (index <? d)), ((a <=? index) && (index <? b));
    try reflexivity. now apply Hzero.
Qed.

(* A later dirty extent can start in a chunk already charged. Only its
   end beyond the previous rounded end adds preparation bytes. *)
Theorem shared_chunk_is_charged_once first previous next :
  first <= previous -> previous <= next ->
  previous - first + (next - previous) = next - first.
Proof. lia. Qed.

(* An append contained in the last chunk uses a captured prefix up to
   the old EOF and the exact dirty suffix after it. *)
Theorem captured_tail_append_matches_guarded
    chunk_start eof next offset prior captured patch :
  chunk_start <= offset < next ->
  (forall i, chunk_start <= i < eof -> captured i = prior i) ->
  overwrite_range_byte eof next prior patch offset =
  if offset <? eof then captured offset else patch (offset - eof).
Proof.
  intros [Hstart Hnext] Hexact. unfold overwrite_range_byte.
  assert (B : (offset <? next) = true) by now apply Nat.ltb_lt.
  rewrite B. destruct (offset <? eof) eqn:E.
  - apply Nat.ltb_lt in E.
    assert (A : (eof <=? offset) = false) by now apply Nat.leb_gt.
    rewrite A. symmetry. apply Hexact. lia.
  - apply Nat.ltb_ge in E.
    assert (A : (eof <=? offset) = true) by now apply Nat.leb_le.
    now rewrite A.
Qed.

(* The next chunk begins after the old EOF. Its first byte is the append
   byte at the split, not the beginning of the append or an old byte. *)
Theorem captured_tail_append_next_chunk_matches_guarded
    eof boundary next row_offset prior patch :
  eof <= boundary -> boundary + row_offset < next ->
  overwrite_range_byte eof next prior patch (boundary + row_offset) =
    patch ((boundary - eof) + row_offset).
Proof.
  intros E N. unfold overwrite_range_byte.
  assert (A : (eof <=? boundary + row_offset) = true) by (apply Nat.leb_le; lia).
  assert (B : (boundary + row_offset <? next) = true) by now apply Nat.ltb_lt.
  rewrite A, B. cbn. f_equal. lia.
Qed.

(* Between the predecessor EOF and the first dirty byte, guarded growth
   and preparing from a captured prefix both contribute only zeros. *)
Theorem captured_tail_gap_matches_guarded
    chunk_start eof start next offset prior captured patch :
  chunk_start <= offset < next -> eof <= start ->
  (forall i, chunk_start <= i < eof -> captured i = prior i) ->
  overwrite_range_byte start next (fun i => if i <? eof then prior i else 0) patch offset =
    if offset <? eof then captured offset
    else if offset <? start then 0 else patch (offset - start).
Proof.
  intros [L R] E H. unfold overwrite_range_byte.
  assert (B : (offset <? next) = true) by now apply Nat.ltb_lt.
  rewrite B. destruct (offset <? eof) eqn:F.
  - apply Nat.ltb_lt in F.
    assert (A : (start <=? offset) = false) by (apply Nat.leb_gt; lia).
    rewrite A. symmetry. apply H. lia.
  - apply Nat.ltb_ge in F. destruct (offset <? start) eqn:S.
    + apply Nat.ltb_lt in S. now rewrite (proj2 (Nat.leb_gt start offset) S).
    + apply Nat.ltb_ge in S. now rewrite (proj2 (Nat.leb_le start offset) S).
Qed.

(* When the patch starts in the next chunk, the old tail still changes
   length. It has no patch bytes and must be replaced, not inherited. *)
Theorem next_chunk_growth_tail_matches_guarded
    chunk_start eof boundary start next offset prior captured patch :
  chunk_start <= offset < boundary -> eof <= boundary -> boundary <= start ->
  (forall i, chunk_start <= i < eof -> captured i = prior i) ->
  overwrite_range_byte start next (fun i => if i <? eof then prior i else 0) patch offset =
    if offset <? eof then captured offset else 0.
Proof.
  intros [L R] E S H.
  assert (A : (start <=? offset) = false) by (apply Nat.leb_gt; lia).
  unfold overwrite_range_byte. rewrite A. simpl andb.
  destruct (offset <? eof) eqn:F; [|reflexivity].
  apply Nat.ltb_lt in F. symmetry. apply H. lia.
Qed.

(* Charge the old tail and the new range without charging either twice. *)
Definition short_tail_growth_charge grain tail_base write_base next :=
  if Nat.eqb tail_base write_base then next - tail_base
  else grain + (next - write_base).

Theorem short_tail_growth_charge_ignores_whole_holes grain tail_base write_base next gap :
  tail_base < write_base -> write_base <= next ->
  short_tail_growth_charge grain tail_base (write_base + gap) (next + gap) =
  short_tail_growth_charge grain tail_base write_base next.
Proof.
  intros E N. unfold short_tail_growth_charge.
  assert (A : Nat.eqb tail_base write_base = false) by (apply Nat.eqb_neq; lia).
  assert (B : Nat.eqb tail_base (write_base + gap) = false) by (apply Nat.eqb_neq; lia).
  rewrite A, B. lia.
Qed.

(* Extend the captured tail with zeros, then overlay the in-tail patch.
   No byte outside that patch changes except past the old EOF. *)
Theorem mixed_growth_tail_preserves_unpatched_bytes
    start stop eof boundary offset prior captured patch :
  start < stop -> stop <= eof -> eof < boundary -> offset < boundary ->
  (forall i, i < eof -> captured i = prior i) ->
  overwrite_range_byte start stop (fun i => if i <? eof then captured i else 0) patch offset =
  overwrite_range_byte start stop (fun i => if i <? eof then prior i else 0) patch offset.
Proof.
  intros Start Stop Bound Offset H. unfold overwrite_range_byte.
  destruct ((start <=? offset) && (offset <? stop)); [reflexivity|].
  destruct (offset <? eof) eqn:E; [apply Nat.ltb_lt in E; auto|reflexivity].
Qed.

Fixpoint overlay_buffered_growth (base : nat -> nat)
    (patches : list (nat * nat * (nat -> nat))) : nat -> nat :=
  match patches with
  | nil => base
  | (start, stop, patch) :: rest =>
      overlay_buffered_growth (overwrite_range_byte start stop base patch) rest
  end.

(* A retained tail plus zeros is the exact starting image. Subsequent
   overlays need only the same predecessor byte at each unchanged offset. *)
Theorem bounded_growth_overlays_agree base captured patches offset :
  base offset = captured offset ->
  overlay_buffered_growth base patches offset = overlay_buffered_growth captured patches offset.
Proof.
  revert base captured. induction patches as [|[[start stop] patch] rest IH]; simpl; auto.
  intros base captured Equal. apply IH. unfold overwrite_range_byte.
  destruct ((start <=? offset) && (offset <? stop)); auto.
Qed.

(* A gap between two writes inherits the authenticated predecessor byte. *)
Theorem separated_overwrites_keep_gap base first second a b c d offset :
  a < b -> b <= offset -> offset < c -> c < d ->
  overwrite_range_byte c d (overwrite_range_byte a b base first) second offset = base offset.
Proof.
  intros A B C D. unfold overwrite_range_byte.
  assert ((c <=? offset) = false) as Right by (apply Nat.leb_gt; lia).
  assert ((offset <? b) = false) as Left by (apply Nat.ltb_ge; lia).
  rewrite Right, Left, Bool.andb_false_r. reflexivity.
Qed.

(* Separate patches need not span the boundary to use both predecessors.
   Projecting the edits onto their own chunks preserves the same image. *)
Theorem adjacent_separated_overwrites_project base first second a b c d boundary offset :
  b <= boundary -> boundary <= c ->
  overwrite_range_byte c d (overwrite_range_byte a b base first) second offset =
  (if offset <? boundary then overwrite_range_byte a b base first offset
   else overwrite_range_byte c d base second offset).
Proof.
  intros Left Right. unfold overwrite_range_byte.
  destruct (offset <? boundary) eqn:Side.
  - apply Nat.ltb_lt in Side. assert ((c <=? offset) = false) as E by (apply Nat.leb_gt; lia).
    now rewrite E.
  - apply Nat.ltb_ge in Side. assert ((offset <? b) = false) as E by (apply Nat.ltb_ge; lia).
    now rewrite E, Bool.andb_false_r.
Qed.

(* An omitted intervening chunk can keep its old selected row. *)
Theorem separated_overwrites_keep_intervening_chunk grain first last offset base p q a b c d :
  0 < grain -> first < offset / grain -> offset / grain < last ->
  b <= (first + 1) * grain -> last * grain <= c ->
  overwrite_range_byte c d (overwrite_range_byte a b base p) q offset = base offset.
Proof.
  intros Positive Left Right First Last. unfold overwrite_range_byte.
  pose proof (Nat.div_mod offset grain ltac:(lia)) as Eq.
  pose proof (Nat.mod_upper_bound offset grain ltac:(lia)) as Rem.
  assert ((c <=? offset) = false) as C by (apply Nat.leb_gt; nia).
  assert ((offset <? b) = false) as B by (apply Nat.ltb_ge; nia).
  now rewrite C, B, Bool.andb_false_r.
Qed.

(* The per-chunk encoder may omit all patches which do not cover the
   byte it is computing. Folding the remaining patches is equivalent. *)
Theorem bounded_overlay_projection base patches offset :
  overlay_buffered_growth base patches offset =
  overlay_buffered_growth base
    (filter (fun '(start, stop, _) => (start <=? offset) && (offset <? stop)) patches) offset.
Proof.
  revert base. induction patches as [|[[start stop] patch] rest IH]; simpl; auto.
  intros base. destruct ((start <=? offset) && (offset <? stop)) eqn:Hit; simpl.
  - apply IH.
  - rewrite (IH (overwrite_range_byte start stop base patch)).
    apply bounded_growth_overlays_agree.
    now unfold overwrite_range_byte; rewrite Hit.
Qed.

(* A full-chunk patch does not need any predecessor bytes on that chunk. *)
Theorem full_side_overlay_needs_no_predecessor base patch start stop offset :
  start <= offset < stop ->
  overwrite_range_byte start stop base patch offset = patch (offset - start).
Proof.
  intros [Left Right]. unfold overwrite_range_byte.
  apply Nat.leb_le in Left. apply Nat.ltb_lt in Right.
  now rewrite Left, Right.
Qed.

(* Ordered endpoints suffice to bound every edited byte, even when an
   individual extent crosses the boundary between the two chunks. *)
Theorem bounded_crossing_edit_stays_in_pair grain left start stop offset :
  0 < grain -> left * grain <= start -> stop <= (left + 2) * grain ->
  start <= offset < stop -> left <= offset / grain < left + 2.
Proof.
  intros Positive Start Stop Range.
  pose proof (Nat.div_mod offset grain ltac:(lia)) as Eq.
  pose proof (Nat.mod_upper_bound offset grain ltac:(lia)) as Rem.
  nia.
Qed.

(* A patch crossing the old EOF is applied to an already zero-extended
   tail. Any unpatched byte past that EOF still reads as zero. *)
Theorem crossing_growth_keeps_unwritten_zero base patches eof offset :
  eof <= offset ->
  (forall start stop patch, In (start, stop, patch) patches -> offset < start \/ stop <= offset) ->
  overlay_buffered_growth (fun i => if i <? eof then base i else 0) patches offset = 0.
Proof.
  intros Eof Miss. rewrite bounded_overlay_projection.
  assert (filter (fun '(start, stop, _) => (start <=? offset) && (offset <? stop)) patches = nil) as Empty.
  { induction patches as [|[[start stop] patch] rest IH]; simpl; auto.
    destruct (Miss start stop patch (or_introl eq_refl)) as [Before | After].
    - apply Nat.leb_gt in Before. rewrite Before. apply IH.
      intros a b p InRest. exact (Miss a b p (or_intror InRest)).
    - apply Nat.ltb_ge in After. rewrite After, Bool.andb_false_r.
      apply IH. intros a b p InRest. exact (Miss a b p (or_intror InRest)). }
  rewrite Empty. simpl. apply Nat.ltb_ge in Eof. now rewrite Eof.
Qed.

(* An earlier replacement cannot affect any byte of the captured tail. *)
Theorem earlier_replacement_preserves_tail_seed prior patch start stop tail offset :
  stop <= tail -> tail <= offset ->
  overwrite_range_byte start stop prior patch offset = prior offset.
Proof.
  intros End Tail. unfold overwrite_range_byte.
  assert ((offset <? stop) = false) as E by (apply Nat.ltb_ge; lia).
  now rewrite E, Bool.andb_false_r.
Qed.

Theorem separate_new_extents_share_no_chunk_and_fit grain a b first_end second_end :
  a < first_end <= a + grain -> a + grain <= b -> b < second_end <= b + grain ->
  first_end <= b /\ grain + grain + (second_end - b) <= 3 * grain.
Proof. lia. Qed.

Theorem two_new_extents_charge_once grain new_base first_start first_end second_start next :
  new_base <= first_start < first_end -> first_end <= second_start < next ->
  next <= new_base + grain ->
  (first_end - first_start) + (next - second_start) <= next - new_base /\
  grain + (next - new_base) <= grain + grain.
Proof. lia. Qed.

(* A gap wholly outside the predecessor and the patch is absent from the
   sparse chunk batch. Reading an absent chunk supplies these same zeros. *)
Theorem skipped_growth_chunk_reads_as_zero eof start next offset prior patch :
  eof <= offset < start ->
  overwrite_range_byte start next (fun i => if i <? eof then prior i else 0) patch offset = 0.
Proof.
  intros [E S]. unfold overwrite_range_byte.
  rewrite (proj2 (Nat.leb_gt start offset) S). simpl andb.
  now rewrite (proj2 (Nat.ltb_ge offset eof) E).
Qed.

Theorem captured_tail_overwrite_through_eof_matches_guarded
    chunk_start start eof next offset prior captured patch :
  chunk_start <= offset < next -> start < eof ->
  (forall i, chunk_start <= i < start -> captured i = prior i) ->
  overwrite_range_byte start next prior patch offset =
    if offset <? start then captured offset else patch (offset - start).
Proof.
  intros [L R] E H. unfold overwrite_range_byte.
  assert (B : (offset <? next) = true) by now apply Nat.ltb_lt.
  rewrite B. destruct (offset <? start) eqn:S.
  - apply Nat.ltb_lt in S. rewrite (proj2 (Nat.leb_gt start offset) S).
    symmetry. apply H. lia.
  - apply Nat.ltb_ge in S. now rewrite (proj2 (Nat.leb_le start offset) S).
Qed.

Theorem captured_tail_append_third_chunk_matches_guarded
    eof boundary grain next row_offset prior patch :
  eof <= boundary -> boundary + grain + row_offset < next ->
  overwrite_range_byte eof next prior patch (boundary + grain + row_offset) =
    patch ((boundary - eof) + grain + row_offset).
Proof.
  intros E N.
  rewrite captured_tail_append_next_chunk_matches_guarded by lia.
  f_equal. lia.
Qed.

(* Moving a pure decoder over owner release cannot change its result for
   the same receipt-bound bytes. Failure produces nothing to seal. *)
Section CapturedTailDecode.
Context {Bytes Prefix Payload : Type}.
Variable decode : Bytes -> option Prefix.
Variable encode_tail : Prefix -> Payload.

Definition decode_and_prepare_tail bytes := option_map encode_tail (decode bytes).

Theorem detached_tail_decode_matches_guarded captured guarded :
  captured = guarded ->
  decode_and_prepare_tail captured = option_map encode_tail (decode guarded).
Proof. now intros ->. Qed.

Theorem detached_tail_decode_refusal_is_unready bytes :
  decode bytes = None -> decode_and_prepare_tail bytes = None.
Proof. intro H. unfold decode_and_prepare_tail. now rewrite H. Qed.
End CapturedTailDecode.

(* A verified hole has no payload to capture. The retained prefix must
   be zero, and this substitute is valid only for a still-sparse tail. *)
Theorem sparse_tail_append_prepares_exact_prefix start eof next offset prior patch :
  start <= offset < next ->
  (forall i, start <= i < eof -> prior i = 0) ->
  overwrite_range_byte eof next prior patch offset =
    if offset <? eof then 0 else patch (offset - eof).
Proof.
  intros Bounds Hole.
  apply (captured_tail_append_matches_guarded start eof next offset prior (fun _ => 0) patch Bounds).
  intros i H. symmetry. now apply Hole.
Qed.

Definition live_hole_prefix (sparse : bool) (pending : nat) :=
  if sparse then Some pending else None.

Theorem sparse_tail_requires_live_hole_and_keeps_zero sparse pending :
  (live_hole_prefix sparse pending = Some pending -> sparse = true) /\
  live_hole_prefix true 0 = Some 0.
Proof. destruct sparse; cbn; intuition discriminate. Qed.

Definition partial_chunk_byte (old patch : nat -> nat) start len i :=
  if (start <=? i) && (i <? start + len) then patch (i - start) else old i.

Theorem two_verified_holes_supply_no_predecessor_bytes old patch split start len i :
  (forall j, j < split -> old j = 0) ->
  (forall j, split <= j -> old j = 0) ->
  partial_chunk_byte (fun _ => 0) patch start len i =
  partial_chunk_byte old patch start len i.
Proof.
  intros Left Right. unfold partial_chunk_byte.
  destruct ((start <=? i) && (i <? start + len)); [reflexivity|].
  destruct (Nat.lt_ge_cases i split); symmetry; auto.
Qed.

Theorem one_sided_chunk_overwrite_preserves_unwritten_bytes old patch start len i :
  i < start \/ start + len <= i ->
  partial_chunk_byte old patch start len i = old i.
Proof.
  unfold partial_chunk_byte. intros [Prefix | Suffix].
  - apply Nat.leb_gt in Prefix. now rewrite Prefix.
  - apply Nat.ltb_ge in Suffix. now rewrite Suffix, andb_false_r.
Qed.

Theorem detached_partial_chunk_matches_guarded
    old captured patch start len i verified live_birth :
  (verified && live_birth)%bool = true ->
  (verified = true -> live_birth = true -> captured i = old i) ->
  partial_chunk_byte captured patch start len i = partial_chunk_byte old patch start len i.
Proof.
  intros Verified Exact. apply andb_true_iff in Verified as [Read Birth].
  unfold partial_chunk_byte. destruct ((start <=? i) && (i <? start + len))%bool;
    auto.
Qed.

Theorem partial_hole_matches_guarded_and_keeps_zero old patch start len i :
  old i = 0 ->
  partial_chunk_byte (fun _ => 0) patch start len i = partial_chunk_byte old patch start len i /\
  partial_chunk_byte (fun _ => 0) (fun _ => 0) start len i = 0.
Proof.
  intro Hole. unfold partial_chunk_byte.
  destruct ((start <=? i) && (i <? start + len))%bool; auto.
Qed.

(* One split, two independently verified predecessors: a zero left chunk
   and an exact live birth on the right. Reassembly uses the guarded byte
   at every offset, including the first byte after the split. *)
Theorem partial_hole_crossing_matches_guarded
    split i left right captured patch start len verified live_birth :
  left i = 0 ->
  (verified && live_birth)%bool = true ->
  (verified = true -> live_birth = true -> captured i = right i) ->
  partial_chunk_byte (fun j => if j <? split then 0 else captured j) patch start len i =
  partial_chunk_byte (fun j => if j <? split then left j else right j) patch start len i.
Proof.
  intros Hole Live Exact. apply andb_true_iff in Live as [Read Birth].
  unfold partial_chunk_byte.
  destruct ((start <=? i) && (i <? start + len))%bool; auto.
  destruct (i <? split); auto.
Qed.

Definition live_predecessor_pair left_read right_read left_birth right_birth :=
  (left_read && right_read && left_birth && right_birth)%bool.

Theorem two_predecessor_overwrite_matches_guarded
    split i left right captured_left captured_right patch start len lr rr lb rb :
  live_predecessor_pair lr rr lb rb = true ->
  (lr = true -> lb = true -> captured_left i = left i) ->
  (rr = true -> rb = true -> captured_right i = right i) ->
  partial_chunk_byte (fun j => if j <? split then captured_left j else captured_right j) patch start len i =
  partial_chunk_byte (fun j => if j <? split then left j else right j) patch start len i.
Proof.
  unfold live_predecessor_pair.
  intros Live Left Right.
  repeat rewrite andb_true_iff in Live. destruct Live as [[[LR RR] LB] RB].
  unfold partial_chunk_byte.
  destruct ((start <=? i) && (i <? start + len))%bool; auto.
  destruct (i <? split); auto.
Qed.

Theorem fully_covered_side_uses_only_patch old patch start len side_begin side_end i :
  start <= side_begin -> side_end <= start + len -> side_begin <= i < side_end ->
  partial_chunk_byte old patch start len i = patch (i - start).
Proof.
  intros. unfold partial_chunk_byte.
  assert (A : (start <=? i) = true) by (apply Nat.leb_le; lia).
  assert (B : (i <? start + len) = true) by (apply Nat.ltb_lt; lia).
  now rewrite A, B.
Qed.

Theorem two_predecessor_overwrite_refuses_stale_birth lr rr lb rb :
  lb = false \/ rb = false -> live_predecessor_pair lr rr lb rb = false.
Proof. destruct lr, rr, lb, rb; cbn; intuition discriminate. Qed.

(* A data-to-hole overwrite neither inherits bytes on the right nor
   discards the verified left prefix. The right stays sparse for zeros. *)
Theorem partial_data_to_hole_matches_guarded
    split i left right captured patch start len verified live_birth :
  right i = 0 ->
  (verified && live_birth)%bool = true ->
  (verified = true -> live_birth = true -> captured i = left i) ->
  partial_chunk_byte (fun j => if j <? split then captured j else 0) patch start len i =
  partial_chunk_byte (fun j => if j <? split then left j else right j) patch start len i.
Proof.
  intros Hole Live Exact. apply andb_true_iff in Live as [Read Birth].
  unfold partial_chunk_byte.
  destruct ((start <=? i) && (i <? start + len))%bool; auto.
  destruct (i <? split); auto.
Qed.

(* Aligned old EOF needs no synthetic tail. Unchanged bytes in the one
   selected old chunk come from its live birth; new chunks start at zero. *)
Definition mixed_growth_base eof old i := if i <? eof then old i else 0.

Theorem aligned_mixed_growth_matches_guarded
    eof i start len old captured patch verified live_birth :
  (verified && live_birth)%bool = true ->
  (verified = true -> live_birth = true -> captured i = old i) ->
  partial_chunk_byte (mixed_growth_base eof captured) patch start len i =
  partial_chunk_byte (mixed_growth_base eof old) patch start len i.
Proof.
  intros Live Exact. apply andb_true_iff in Live as [Read Birth].
  unfold partial_chunk_byte, mixed_growth_base.
  destruct ((start <=? i) && (i <? start + len))%bool; auto.
  destruct (i <? eof); auto.
Qed.

Theorem aligned_mixed_growth_leaves_gap old_end growth_start i :
  old_end <= i < growth_start ->
  mixed_growth_base old_end (fun _ => 1) i = 0.
Proof.
  intros [Below _]. unfold mixed_growth_base.
  now rewrite (proj2 (Nat.ltb_ge _ _) Below).
Qed.

(* Crossing aligned EOF with one patch leaves the captured prefix before
   the write and needs no predecessor bytes in the newly added suffix. *)
Theorem aligned_crossing_preserves_prefix_and_uses_patch
    eof start len i old captured patch verified live_birth :
  start < eof < start + len -> i < start + len ->
  (verified && live_birth)%bool = true ->
  (verified = true -> live_birth = true -> captured i = old i) ->
  partial_chunk_byte (mixed_growth_base eof captured) patch start len i =
  (if i <? start then old i else patch (i - start)).
Proof.
  intros Cross Bound Live Exact.
  rewrite (aligned_mixed_growth_matches_guarded eof i start len old captured patch verified live_birth Live Exact).
  unfold partial_chunk_byte, mixed_growth_base.
  rewrite (proj2 (Nat.ltb_lt _ _) Bound), andb_true_r.
  destruct (i <? start) eqn:Prefix.
  - apply Nat.ltb_lt in Prefix.
    rewrite (proj2 (Nat.leb_gt _ _) Prefix), (proj2 (Nat.ltb_lt i eof)) by lia.
    reflexivity.
  - apply Nat.ltb_ge in Prefix.
    now rewrite (proj2 (Nat.leb_le _ _) Prefix).
Qed.

(* Both patches use one authenticated old chunk. In the gap between them
   the old byte remains visible; applying either patch does not change it. *)
Theorem aligned_growth_separated_patches_keep_old_gap
    eof i first len second len2 old captured left right verified live_birth :
  first + len <= i < second -> i < eof ->
  (verified && live_birth)%bool = true ->
  (verified = true -> live_birth = true -> captured i = old i) ->
  partial_chunk_byte
    (partial_chunk_byte (mixed_growth_base eof captured) left first len)
    right second len2 i = old i.
Proof.
  intros [Past Before] Old Live Exact.
  unfold partial_chunk_byte.
  rewrite (proj2 (Nat.leb_gt _ _) Before),
    (proj2 (Nat.ltb_ge _ _) Past), andb_false_r.
  unfold mixed_growth_base. rewrite (proj2 (Nat.ltb_lt _ _) Old).
  apply andb_true_iff in Live as [Read Birth]. now apply Exact.
Qed.

(* The new chunk ranges are sorted. Charge only the part of each range
   beyond the previous end, not the gap before it or an overlap. *)
Definition additional_chunk_bytes previous_end first stop :=
  stop - Nat.max previous_end first.

Theorem aligned_growth_same_new_chunk_single_charge first stop :
  first <= stop ->
  additional_chunk_bytes 0 first stop + additional_chunk_bytes stop first stop = stop - first.
Proof.
  intros Ordered. unfold additional_chunk_bytes.
  rewrite Nat.max_0_l, (Nat.max_l stop first) by exact Ordered. lia.
Qed.

Theorem aligned_growth_new_chunk_gap_is_uncharged previous_end first stop :
  previous_end <= first -> additional_chunk_bytes previous_end first stop = stop - first.
Proof. intros Ordered. unfold additional_chunk_bytes. now rewrite Nat.max_r. Qed.

(* A later extent does not turn the gap after an aligned crossing into
   old data. Neither patch touches the gap, which is already beyond EOF. *)
Theorem aligned_crossing_with_later_extent_keeps_hole
    eof i start len later later_len old crossing suffix :
  eof <= start + len -> start + len <= i < later ->
  partial_chunk_byte
    (partial_chunk_byte (mixed_growth_base eof old) crossing start len)
    suffix later later_len i = 0.
Proof.
  intros Eof [Past Before]. unfold partial_chunk_byte.
  rewrite (proj2 (Nat.leb_gt _ _) Before),
    (proj2 (Nat.ltb_ge _ _) Past), andb_false_r.
  unfold mixed_growth_base. rewrite (proj2 (Nat.ltb_ge i eof)) by lia.
  reflexivity.
Qed.

(* The early patch ends within the old chunk. Beyond EOF, the crossing
   patch supplies all bytes up to its end without reading the old chunk. *)
Theorem aligned_crossing_after_early_patch_uses_write_beyond_eof
    eof early early_len crossing crossing_len i old first last :
  early + early_len <= crossing -> crossing < eof ->
  eof <= i < crossing + crossing_len ->
  partial_chunk_byte
    (partial_chunk_byte (mixed_growth_base eof old) first early early_len)
    last crossing crossing_len i = last (i - crossing).
Proof.
  intros Ordered Start [Below Bound].
  unfold partial_chunk_byte.
  rewrite (proj2 (Nat.leb_le crossing i)) by lia.
  now rewrite (proj2 (Nat.ltb_lt _ _) Bound).
Qed.

(* Patches in the same authenticated chunk do not change bytes between
   them. A third patch after the gap does not consume another seed. *)
Theorem aligned_growth_three_old_patches_keep_gap
    eof i first len second len2 third len3 old captured a b c verified live_birth :
  first + len <= i < second -> second <= third -> i < eof ->
  (verified && live_birth)%bool = true ->
  (verified = true -> live_birth = true -> captured i = old i) ->
  partial_chunk_byte
    (partial_chunk_byte
      (partial_chunk_byte (mixed_growth_base eof captured) a first len)
      b second len2) c third len3 i = old i.
Proof.
  intros Gap Ordered Old Live Exact.
  assert (Before : (third <=? i) = false) by (apply Nat.leb_gt; lia).
  unfold partial_chunk_byte at 1. rewrite Before. cbn.
  now apply (aligned_growth_separated_patches_keep_old_gap eof i first len second len2 old captured a b verified live_birth).
Qed.

(* Fully covered old chunks require no predecessor bytes. Only untouched
   bytes in the partially covered chunk depend on its authenticated seed. *)
Theorem aligned_growth_full_replacement_needs_no_seed
    i begin stop old seed patch start len :
  start <= begin -> stop <= start + len -> begin <= i < stop ->
  partial_chunk_byte seed patch start len i =
  partial_chunk_byte old patch start len i.
Proof.
  intros Start End Inside.
  rewrite (fully_covered_side_uses_only_patch seed patch start len begin stop i Start End Inside).
  symmetry.
  now apply (fully_covered_side_uses_only_patch old patch start len begin stop i).
Qed.

(* One write may fully supply an earlier chunk and end partway through
   the growing tail; old bytes after the write still come from the seed. *)
Theorem short_tail_growth_full_prefix_keeps_old_suffix
    start len i eof old captured patch verified live_birth :
  start + len <= i < eof ->
  (verified && live_birth)%bool = true ->
  (verified = true -> live_birth = true -> captured i = old i) ->
  partial_chunk_byte (mixed_growth_base eof captured) patch start len i = old i.
Proof.
  intros [Past BeforeEof] Live Exact.
  apply andb_true_iff in Live as [Read Birth].
  unfold partial_chunk_byte, mixed_growth_base.
  now rewrite (proj2 (Nat.ltb_ge _ _) Past), andb_false_r,
    (proj2 (Nat.ltb_lt _ _) BeforeEof), (Exact Read Birth).
Qed.

(* The two fully supplied chunks of a three-chunk overwrite are independent
   of the predecessor. Only the partial end may use authenticated old bytes. *)
Theorem contiguous_overwrite_two_full_chunks_need_no_seed
    i begin boundary stop old seed patch start len :
  start <= begin -> stop <= start + len ->
  (begin <= i < boundary \/ boundary <= i < stop) ->
  begin <= boundary <= stop ->
  partial_chunk_byte seed patch start len i =
  partial_chunk_byte old patch start len i.
Proof.
  intros Start End InChunk Order.
  assert (Inside : begin <= i < stop) by (destruct InChunk; lia).
  rewrite (fully_covered_side_uses_only_patch seed patch start len begin stop i Start End Inside).
  symmetry.
  now apply (fully_covered_side_uses_only_patch old patch start len begin stop i).
Qed.

(* Preparing separated full replacements does not materialize an untouched
   hole between them: each overlay misses every byte in the hole. *)
Theorem separated_overwrite_preserves_skipped_hole
    first first_len second second_len i left right :
  first + first_len <= i < second ->
  partial_chunk_byte (partial_chunk_byte (fun _ => 0) left first first_len)
    right second second_len i = 0.
Proof.
  intros [Past Before]. unfold partial_chunk_byte.
  now rewrite (proj2 (Nat.leb_gt _ _) Before),
    (proj2 (Nat.ltb_ge _ _) Past), andb_false_r.
Qed.

(* A contiguous overwrite needs authenticated old bytes at the two ends,
   but never for any byte in the fully supplied middle chunk. *)
Theorem contiguous_overwrite_middle_needs_no_seed
    i middle_start middle_end old patch start len :
  start <= middle_start -> middle_end <= start + len ->
  middle_start <= i < middle_end ->
  partial_chunk_byte old patch start len i = patch (i - start).
Proof. exact (fully_covered_side_uses_only_patch old patch start len middle_start middle_end i). Qed.

(* Disjoint end writes cannot change an explicitly supplied middle;
   its encoding is independent of every byte in the predecessor. *)
Theorem separated_overwrite_middle_uses_only_patch
    i left left_len middle middle_len right right_len old a b c :
  left + left_len <= middle -> middle + middle_len <= right ->
  middle <= i < middle + middle_len ->
  partial_chunk_byte
    (partial_chunk_byte (partial_chunk_byte old a left left_len) b middle middle_len)
    c right right_len i = b (i - middle).
Proof.
  intros _ Ordered Inside.
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by (left; lia).
  now apply (fully_covered_side_uses_only_patch
    (partial_chunk_byte old a left left_len) b middle middle_len middle (middle + middle_len) i).
Qed.

(* The paired read may skip a hole before the fully supplied middle.
   No overlay maps the hole; only the two partial ends require old bytes. *)
Theorem sparse_paired_overwrite_preserves_skipped_hole
    i left left_len middle middle_len right right_len a b c :
  left + left_len <= i < middle -> middle <= right ->
  partial_chunk_byte
    (partial_chunk_byte (partial_chunk_byte (fun _ => 0) a left left_len) b middle middle_len)
    c right right_len i = 0.
Proof.
  intros Gap Ordered.
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by (left; lia).
  now apply separated_overwrite_preserves_skipped_hole.
Qed.

(* Bytes supplied by a full replacement do not require a seed even when
   the two other writes both lie on the same side of that replacement. *)
Theorem paired_full_edge_uses_only_patch
    i full len left left_len right right_len old data a b :
  left + left_len <= right ->
  (full + len <= left \/ right + right_len <= full) ->
  full <= i < full + len ->
  partial_chunk_byte
    (partial_chunk_byte (partial_chunk_byte old data full len) a left left_len)
    b right right_len i = data (i - full).
Proof.
  intros Ordered Edge Inside.
  assert (OutsideLeft : i < left \/ left + left_len <= i) by (destruct Edge; lia).
  assert (OutsideRight : i < right \/ right + right_len <= i) by (destruct Edge; lia).
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by exact OutsideRight.
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by exact OutsideLeft.
  now apply (fully_covered_side_uses_only_patch old data full len full (full + len) i).
Qed.

(* Growth may use a paired lease for the two old writes. Beyond aligned
   EOF, the full replacement depends on neither predecessor. *)
Theorem aligned_paired_growth_uses_new_bytes
    i eof left left_len right right_len start len old a b patch :
  left + left_len <= eof -> right + right_len <= eof ->
  eof <= start -> start <= i < start + len ->
  partial_chunk_byte
    (partial_chunk_byte
      (partial_chunk_byte (mixed_growth_base eof old) a left left_len)
      b right right_len) patch start len i = patch (i - start).
Proof.
  intros _ _ _ Inside.
  now apply (fully_covered_side_uses_only_patch
    (partial_chunk_byte (partial_chunk_byte (mixed_growth_base eof old) a left left_len)
      b right right_len) patch start len start (start + len) i).
Qed.

(* The paired read still needs no seed for a fully supplied short EOF
   chunk, and its charge uses the logical length rather than a full grain. *)
Theorem aligned_paired_growth_short_chunk
    grain eof left left_len right right_len start len i old a b patch :
  left + left_len <= eof -> right + right_len <= eof -> eof <= start ->
  0 < len < grain -> start <= i < start + len ->
  partial_chunk_byte
    (partial_chunk_byte
      (partial_chunk_byte (mixed_growth_base eof old) a left left_len)
      b right right_len) patch start len i = patch (i - start) /\
  2 * grain + len < 3 * grain.
Proof.
  intros Left Right New Short Inside. split.
  - now apply (aligned_paired_growth_uses_new_bytes i eof left left_len right right_len start len old a b patch).
  - lia.
Qed.

(* The paired read is only for old chunks. An unwritten prefix of the
   new final chunk stays zero even after the two old patches. *)
Theorem aligned_paired_growth_unwritten_prefix_is_zero
    i eof left left_len right right_len start len old a b patch :
  left + left_len <= eof -> right + right_len <= eof -> eof <= i < start ->
  partial_chunk_byte
    (partial_chunk_byte
      (partial_chunk_byte (mixed_growth_base eof old) a left left_len)
      b right right_len) patch start len i = 0.
Proof.
  intros Left Right Gap.
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by (left; lia).
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by (right; lia).
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by (right; lia).
  unfold mixed_growth_base. now rewrite (proj2 (Nat.ltb_ge i eof)) by lia.
Qed.

(* The paired read can retain an earlier chunk and the short old tail.
   Extending the tail's image supplies zeros, not old bytes past EOF. *)
Theorem paired_short_tail_preserves_old_and_zero_suffix
    i eof start len captured old patch verified live_birth :
  (i < start \/ start + len <= i) ->
  (verified && live_birth)%bool = true ->
  (verified = true -> live_birth = true -> captured i = old i) ->
  partial_chunk_byte (mixed_growth_base eof captured) patch start len i =
  mixed_growth_base eof old i.
Proof.
  intros Outside Live Exact.
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by exact Outside.
  unfold mixed_growth_base.
  destruct (i <? eof); [| reflexivity].
  apply andb_true_iff in Live as [Read Birth]. now apply Exact.
Qed.

(* Growth ending in the old tail needs no third image: the full earlier
   chunk and the enlarged tail fit within two grains. *)
Theorem paired_growth_within_tail_is_bounded grain tail_start eof next :
  tail_start < eof < next -> next <= tail_start + grain ->
  grain + (next - tail_start) <= 2 * grain.
Proof. lia. Qed.

(* Even when neither patch touches it, the old tail is an output row:
   it retains the pre-EOF bytes and supplies zeros through the next grain. *)
Theorem paired_untouched_tail_matches_guarded
    i eof tail_start tail_end left left_len right right_len old a b :
  left + left_len <= tail_start -> tail_end <= right ->
  tail_start <= i < tail_end ->
  partial_chunk_byte (partial_chunk_byte (mixed_growth_base eof old)
    a left left_len) b right right_len i = mixed_growth_base eof old i.
Proof.
  intros Left Right InTail.
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by (left; lia).
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by (right; lia).
  reflexivity.
Qed.

(* The paired walk charges three full grains and only the logical length
   of the last chunk. Unwritten bytes between the new writes stay zero. *)
Theorem aligned_paired_two_new_chunks_fit grain last :
  0 < grain -> 3 * grain + last < 4 * grain <-> last < grain.
Proof. lia. Qed.

Theorem aligned_paired_two_new_chunks_preserve_hole
    i eof left left_len right right_len old a b :
  eof <= left -> left + left_len <= i < right ->
  partial_chunk_byte (partial_chunk_byte (mixed_growth_base eof old)
    a left left_len) b right right_len i = 0.
Proof.
  intros Eof Gap.
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by (left; lia).
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by (right; lia).
  unfold mixed_growth_base. now rewrite (proj2 (Nat.ltb_ge i eof)) by lia.
Qed.

(* The implicit old tail takes a full slot when two new chunks follow
   it. Admission charges the same bytes whether or not a patch hits it. *)
Theorem short_tail_pair_two_new_charge grain tail_start eof last :
  tail_start < eof < tail_start + grain -> last < grain ->
  grain + ((tail_start + grain) - tail_start) + grain + last < 4 * grain.
Proof. lia. Qed.

(* One fully supplied row is independent of both captured predecessors
   and the second disjoint replacement, regardless of their ordering. *)
Theorem four_chunk_overwrite_full_row_needs_no_seed
    i full len other other_len prior new other_bytes :
  full <= i < full + len ->
  (other + other_len <= full \/ full + len <= other) ->
  partial_chunk_byte (partial_chunk_byte prior new full len)
    other_bytes other other_len i = new (i - full).
Proof.
  intros Inside Disjoint.
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by (destruct Disjoint; [right | left]; lia).
  now apply (fully_covered_side_uses_only_patch prior new full len full (full + len) i).
Qed.

(* Merging a fully supplied old row with the leased rows does not change
   the zero base of the new chunk, including its unwritten prefix. *)
Theorem aligned_growth_full_old_row_leaves_new_prefix_zero
    i eof full len start new_len old replacement patch :
  full + len <= eof -> eof <= i < start ->
  partial_chunk_byte (partial_chunk_byte (mixed_growth_base eof old)
    replacement full len) patch start new_len i = 0.
Proof.
  intros Full Gap.
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by (left; lia).
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by (right; lia).
  unfold mixed_growth_base. now rewrite (proj2 (Nat.ltb_ge i eof)) by lia.
Qed.

(* A fully replaced earlier row does not supply bytes for the growing
   short tail. Retain the tail's exact old bytes and zero-extend it even
   when the dirty extents skip it. *)
Theorem earlier_full_row_leaves_short_tail_base
    i eof tail_start full len captured old replacement :
  full + len <= tail_start -> tail_start <= i ->
  (i < eof -> captured i = old i) ->
  partial_chunk_byte (mixed_growth_base eof captured) replacement full len i =
  mixed_growth_base eof old i.
Proof.
  intros Full Tail Exact.
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by (right; lia).
  unfold mixed_growth_base.
  destruct (i <? eof) eqn:Before; [| reflexivity].
  now apply Exact, Nat.ltb_lt.
Qed.

(* Growth ending within the old short tail needs no new row. The two
   earlier outputs occupy full rows; the enlarged tail occupies only
   the prefix through new EOF, even if EOF reaches its right boundary. *)
Theorem within_old_tail_full_replacement_charge grain tail_start eof next :
  0 < grain -> tail_start < eof < tail_start + grain ->
  eof < next <= tail_start + grain ->
  (next - 1) / grain = tail_start / grain ->
  2 * grain + (next - tail_start) <= 3 * grain.
Proof. lia. Qed.

Theorem within_old_tail_gap_survives_full_replacement
    i eof tail_start full len start patch_len captured old replacement patch :
  full + len <= tail_start -> tail_start <= eof -> eof <= i < start ->
  (forall j, j < eof -> captured j = old j) ->
  partial_chunk_byte (partial_chunk_byte (mixed_growth_base eof captured)
    replacement full len) patch start patch_len i = 0.
Proof.
  intros Full Eof Gap Exact.
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by (left; lia).
  rewrite (earlier_full_row_leaves_short_tail_base i eof tail_start full len
    captured old replacement) by (try lia; apply Exact).
  unfold mixed_growth_base. now rewrite (proj2 (Nat.ltb_ge i eof)) by lia.
Qed.

(* The mirror can supply a prior layout, not a new EOF. Admission
   checks the gap again with the clean live EOF and stored grain. *)
Definition mirrored_eof_gap eof start stop grain :=
  negb (eof mod grain =? 0) && (eof <? start) && (start <? stop) &&
  (start / grain =? eof / grain) && ((stop - 1) / grain - eof / grain <=? 1).

Theorem mirrored_eof_gap_preserves_zero_bytes eof start len grain old patch i :
  mirrored_eof_gap eof start (start + len) grain = true -> eof <= i < start ->
  partial_chunk_byte (mixed_growth_base eof old) patch start len i = 0.
Proof.
  intros _ Gap.
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by (left; lia).
  unfold mixed_growth_base. now rewrite (proj2 (Nat.ltb_ge i eof)) by lia.
Qed.

Theorem mirrored_eof_gap_refuses_a_later_start eof start stop grain :
  eof / grain < start / grain -> mirrored_eof_gap eof start stop grain = false.
Proof.
  intros Later. unfold mirrored_eof_gap.
  assert (start / grain =? eof / grain = false) as Diff by (apply Nat.eqb_neq; lia).
  now rewrite Diff, !andb_false_r.
Qed.

(* The same live short-tail bound also admits a positioned write
   crossing EOF from below. It does not admit a start in an older chunk. *)
Definition mirrored_tail_extension eof start stop grain :=
  negb (eof mod grain =? 0) && (eof <? stop) && (start <? stop) &&
  (start / grain =? eof / grain) && ((stop - 1) / grain - eof / grain <=? 1).

Theorem mirrored_tail_extension_keeps_unwritten_prefix eof start len grain old patch i :
  mirrored_tail_extension eof start (start + len) grain = true -> i < start -> i < eof ->
  partial_chunk_byte (mixed_growth_base eof old) patch start len i = old i.
Proof.
  intros _ Before Old.
  rewrite one_sided_chunk_overwrite_preserves_unwritten_bytes by (left; lia).
  unfold mixed_growth_base. now rewrite (proj2 (Nat.ltb_lt i eof)).
Qed.

Theorem mirrored_tail_extension_requires_start_in_tail eof start stop grain :
  mirrored_tail_extension eof start stop grain = true -> start / grain = eof / grain.
Proof.
  unfold mirrored_tail_extension. repeat rewrite andb_true_iff.
  intros [[[_ _] Same] _]. now apply Nat.eqb_eq in Same.
Qed.

(* Punch clips at EOF; KEEP_SIZE zero range must still account for
   space beyond EOF. Neither can use a whole-chunk plan for a partial edge. *)
Definition mirrored_range_manifest_ok clean current require_in_bounds eof start len grain :=
  let available := eof - start in
  let effective := Nat.min available len in
  clean && current && (negb require_in_bounds || (len <=? available)) &&
  (0 <? effective) && (start mod grain =? 0) &&
  ((effective mod grain =? 0) || (effective =? available)).

Theorem mirrored_range_manifest_requires_live_whole_chunks
    clean current strict eof start len grain :
  mirrored_range_manifest_ok clean current strict eof start len grain = true ->
  clean = true /\ current = true /\
  (strict = true -> len <= eof - start) /\
  0 < Nat.min (eof - start) len /\ start mod grain = 0 /\
  (Nat.min (eof - start) len mod grain = 0 \/ Nat.min (eof - start) len = eof - start).
Proof.
  unfold mirrored_range_manifest_ok. repeat rewrite andb_true_iff.
  intros [[[[[Clean Current] Bound] Nonzero] Start] End].
  apply Nat.ltb_lt in Nonzero. apply Nat.eqb_eq in Start.
  apply orb_true_iff in End. destruct End as [Aligned | Tail]; apply Nat.eqb_eq in Aligned || apply Nat.eqb_eq in Tail;
    repeat split; try assumption; try (intros ->; simpl in Bound; now apply Nat.leb_le in Bound); auto.
Qed.

Theorem mirrored_range_boundary_matches_guarded
    old captured start len i clean current verified birth :
  clean && current && verified && birth = true ->
  (verified = true -> birth = true -> captured i = old i) ->
  partial_chunk_byte captured (fun _ => 0) start len i =
  partial_chunk_byte old (fun _ => 0) start len i.
Proof.
  intros Live Exact. repeat rewrite andb_true_iff in Live.
  destruct Live as [[[_ _] Read] Birth].
  unfold partial_chunk_byte.
  destruct ((start <=? i) && (i <? start + len)); [reflexivity|now apply Exact].
Qed.

(* A two-boundary edit consumes the observations as a pair. An absent,
   unreadable, or stale required row invalidates the entire preparation. *)
Definition mirrored_range_pair_ok clean current left_read right_read left_birth right_birth :=
  clean && current && live_predecessor_pair left_read right_read left_birth right_birth.

Theorem mirrored_range_pair_refuses_incomplete clean current lr rr lb rb :
  lr = false \/ rr = false \/ lb = false \/ rb = false ->
  mirrored_range_pair_ok clean current lr rr lb rb = false.
Proof. destruct clean, current, lr, rr, lb, rb; cbn; intuition discriminate. Qed.

Theorem mirrored_range_pair_matches_guarded
    split i left right captured_left captured_right start len clean current lr rr lb rb :
  mirrored_range_pair_ok clean current lr rr lb rb = true ->
  (lr = true -> lb = true -> captured_left i = left i) ->
  (rr = true -> rb = true -> captured_right i = right i) ->
  partial_chunk_byte (fun j => if j <? split then captured_left j else captured_right j)
    (fun _ => 0) start len i =
  partial_chunk_byte (fun j => if j <? split then left j else right j)
    (fun _ => 0) start len i.
Proof.
  unfold mirrored_range_pair_ok. rewrite andb_true_iff.
  intros [_ Ready] Left Right.
  exact (two_predecessor_overwrite_matches_guarded split i left right captured_left captured_right
    (fun _ => 0) start len lr rr lb rb Ready Left Right).
Qed.

(* Accept absence only from the same current manifest. Read failure on a
   materialized row cannot supply hole evidence or waive a birth check. *)
Definition mirrored_range_hole_ok clean current hole data_read data_birth :=
  clean && current && hole && data_read && data_birth.

Theorem mirrored_range_hole_refuses_unverified clean current hole data_read data_birth :
  current = false \/ hole = false \/ data_read = false \/ data_birth = false ->
  mirrored_range_hole_ok clean current hole data_read data_birth = false.
Proof. destruct clean, current, hole, data_read, data_birth; cbn; intuition discriminate. Qed.

Theorem mirrored_range_hole_matches_guarded
    hole_first split i sparse data captured start len clean current hole data_read data_birth :
  mirrored_range_hole_ok clean current hole data_read data_birth = true ->
  (hole = true -> sparse i = 0) ->
  (data_read = true -> data_birth = true -> captured i = data i) ->
  partial_chunk_byte (fun j => if Bool.eqb hole_first (j <? split) then 0 else captured j)
    (fun _ => 0) start len i =
  partial_chunk_byte (fun j => if Bool.eqb hole_first (j <? split) then sparse j else data j)
    (fun _ => 0) start len i.
Proof.
  unfold mirrored_range_hole_ok. repeat rewrite andb_true_iff.
  intros [[[[_ _] Hole] Read] Birth] Sparse Data. unfold partial_chunk_byte.
  destruct ((start <=? i) && (i <? start + len)); [reflexivity|].
  destruct (Bool.eqb hole_first (i <? split)); [symmetry; now apply Sparse|now apply Data].
Qed.

(* A warm aligned shrink changes only the set of inherited chunks.
   The allocation cache avoids rereading old rows, but it does not prove
   that a different manifest or media birth is current. *)
Definition mirrored_aligned_shrink_ok clean warm current verified size eof grain :=
  clean && warm && current && verified && (0 <? size) && (size <? eof) && (size mod grain =? 0).

Theorem mirrored_aligned_shrink_requires_current_warm_layout
    clean warm current verified size eof grain :
  mirrored_aligned_shrink_ok clean warm current verified size eof grain = true ->
  clean = true /\ warm = true /\ current = true /\ verified = true /\ 0 < size < eof /\ size mod grain = 0.
Proof.
  unfold mirrored_aligned_shrink_ok. repeat rewrite andb_true_iff.
  intros [[[[[[Clean Warm] Current] Verified] Nonzero] Shrink] Aligned].
  apply Nat.ltb_lt in Nonzero. apply Nat.ltb_lt in Shrink. apply Nat.eqb_eq in Aligned.
  repeat split; assumption.
Qed.

Theorem mirrored_aligned_shrink_preserves_each_retained_chunk size grain index :
  0 < grain -> size mod grain = 0 -> index * grain < size -> (S index) * grain <= size.
Proof.
  intros Positive Aligned Retained.
  pose proof (Nat.div_mod_eq size grain) as Boundary.
  rewrite Aligned, Nat.add_0_r, (Nat.mul_comm grain) in Boundary.
  rewrite Boundary in Retained |- *.
  apply (proj2 (Nat.mul_lt_mono_pos_r grain index (size / grain) Positive)) in Retained.
  now apply Nat.mul_le_mono_r.
Qed.

(* The owner chooses the retained row from the exact live manifest and
   uses its detached bytes only after both physical births still match. *)
Definition mirror_shrink_tail_byte clean warm parent row current (saved live : nat -> nat) keep i :=
  if i <? keep then
    (if clean && warm && parent && row && current then saved i else live i)
  else 0.

Theorem mirror_shrink_tail_matches_guarded clean warm parent row current saved live keep i :
  (parent = true -> row = true -> current = true -> saved i = live i) ->
  mirror_shrink_tail_byte clean warm parent row current saved live keep i =
  (if i <? keep then live i else 0).
Proof.
  intro Exact. unfold mirror_shrink_tail_byte.
  destruct (i <? keep); [|reflexivity].
  destruct (clean && warm && parent && row && current) eqn:Ready; [|reflexivity].
  repeat rewrite andb_true_iff in Ready. destruct Ready as [[[[_ Warm] Parent] Row] Current].
  now apply Exact.
Qed.

Theorem mirror_shrink_tail_regrowth_is_zero clean warm parent row current saved live keep i :
  keep <= i -> mirror_shrink_tail_byte clean warm parent row current saved live keep i = 0.
Proof. intro Cut. unfold mirror_shrink_tail_byte. apply Nat.ltb_ge in Cut. now rewrite Cut. Qed.

(* A sparse query borrows only the row set. It uses live EOF and applies
   the same projection as a guarded query. A failed verification, stale
   manifest, dirty inode, or fenced owner selects the guarded row set. *)
Definition sparse_seek_rows {Rows : Type} clean unfenced current verified (saved live : Rows) :=
  if clean && unfenced && current && verified then saved else live.

Theorem sparse_seek_uses_live_projection {Rows Reply : Type}
    clean unfenced current verified (saved live : Rows) (project : nat -> Rows -> Reply) eof :
  (current = true -> verified = true -> saved = live) ->
  project eof (sparse_seek_rows clean unfenced current verified saved live) = project eof live.
Proof.
  intros Exact. unfold sparse_seek_rows.
  destruct (clean && unfenced && current && verified) eqn:Ready; [|reflexivity].
  repeat rewrite andb_true_iff in Ready. destruct Ready as [[[_ _] Current] Verified].
  now rewrite (Exact Current Verified).
Qed.

(* Same-size writeback may still allocate a hole. The ready bytes carry no
   ledger quote; the owner authenticates old usage and checks live claims
   and reserves before passing the seal its current authority. *)
Definition observation_allows old planned committed replaced limit :=
  (planned <=? old) || (committed - replaced + planned <=? limit).

Theorem same_size_preparation_cannot_spend_exhausted_obligations
    old planned committed replaced limit :
  old < planned -> limit < committed - replaced + planned ->
  observation_allows old planned committed replaced limit = false.
Proof.
  intros Growth Exhausted. unfold observation_allows.
  rewrite (proj2 (Nat.leb_gt planned old) Growth).
  now apply Nat.leb_gt.
Qed.
