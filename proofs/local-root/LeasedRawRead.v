(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.

(* The positioned buffer contains payload followed by framing. Truncation
   happens only after the same verifier sees the full record. *)
Section PositionedRead.
  Context {Byte : Type}.
  Variable valid : list Byte -> list Byte -> bool.

  Definition finish_read (payload framing : list Byte) :=
    if valid payload framing
    then Some (firstn (length payload) (payload ++ framing))
    else None.

  Theorem positioned_buffer_returns_only_verified_payload payload framing :
    finish_read payload framing =
    if valid payload framing then Some payload else None.
  Proof.
    unfold finish_read. destruct (valid payload framing); [|reflexivity].
    now rewrite firstn_app, firstn_all, Nat.sub_diag, app_nil_r.
  Qed.
End PositionedRead.
Print Assumptions positioned_buffer_returns_only_verified_payload.

(* One row is sufficient for a sparse window, but never substitutes for
   receipt verification. Missing rows contribute only zero bytes. *)
Definition single_row_byte (start stop : nat) (verified : option (nat -> nat)) offset :=
  match verified with
  | Some body => Some (if (start <=? offset) && (offset <? stop)
                       then body (offset - start) else 0)
  | None => None
  end.

Theorem single_row_read_keeps_verified_bytes_and_holes start stop body offset :
  (start <= offset < stop ->
     single_row_byte start stop (Some body) offset = Some (body (offset - start))) /\
  (offset < start \/ stop <= offset ->
     single_row_byte start stop (Some body) offset = Some 0) /\
  single_row_byte start stop None offset = None.
Proof.
  unfold single_row_byte. split.
  - intros [L R]. now rewrite (proj2 (Nat.leb_le _ _) L), (proj2 (Nat.ltb_lt _ _) R).
  - split; [intros [L | R]|reflexivity].
    + now rewrite (proj2 (Nat.leb_gt _ _) L).
    + now rewrite (proj2 (Nat.ltb_ge _ _) R), andb_false_r.
Qed.

(* The owner admits the physical record before releasing the lock. A lease
   rules out reuse while held; a valid disjoint append preserves the bytes
   at the admitted address. Publication and fd lifetime are separate. *)
Section Lease.
  Context {Address Bytes : Type}.
  Variable address : Address.
  Definition unchanged (a b : Address -> Bytes) := a address = b address.
  Inductive step : bool -> (Address -> Bytes) -> (Address -> Bytes) -> Prop :=
  | append live a b : unchanged a b -> step live a b
  | reuse a b : step false a b.

  Inductive running : (Address -> Bytes) -> (Address -> Bytes) -> Prop :=
  | idle a : running a a
  | run a b c : step true a b -> running b c -> running a c.

  Theorem admitted_address_preserved a b : running a b -> unchanged a b.
  Proof.
    induction 1 as [a|a b c move rest IH]; [reflexivity|].
    inversion move; subst. unfold unchanged in *. congruence.
  Qed.
End Lease.

(* Absence of rows means zero only in a verified manifest window. The
   returned length is the request clipped to the selected inode's EOF. *)
Definition hole_window (verified empty : bool) (eof offset requested : nat) :=
  if verified && empty then Some (repeat 0 (Nat.min (eof - offset) requested)) else None.

Theorem hole_window_requires_verified_absence verified empty eof offset requested bytes :
  hole_window verified empty eof offset requested = Some bytes ->
  verified = true /\ empty = true /\
  length bytes = Nat.min (eof - offset) requested /\ Forall (eq 0) bytes.
Proof.
  destruct verified, empty; simpl; try discriminate.
  intros E. inversion E; subst. repeat split; try reflexivity.
  - apply repeat_length.
  - clear E. induction (Nat.min (eof - offset) requested); simpl; constructor; auto.
Qed.

(* A shorter read is eligible only when it is a complete, aligned chunk of
   the verified layout. The selected row cannot cover either neighbor. *)
Theorem aligned_read_stays_in_one_chunk grain index offset bytes :
  0 < grain -> bytes = grain ->
  index * grain <= offset < index * grain + bytes -> offset / grain = index.
Proof.
  intros G -> H. symmetry. apply Nat.div_unique with (r := offset - index * grain); nia.
Qed.

(* An unaligned request no wider than one grain can use at most two rows. *)
Theorem short_read_touches_at_most_two_chunks grain start width offset :
  0 < grain -> width <= grain ->
  start <= offset < start + width ->
  start / grain <= offset / grain <= S (start / grain).
Proof.
  intros G W [L R]. split.
  - pose proof (Nat.div_mod start grain ltac:(lia)).
    pose proof (Nat.div_mod offset grain ltac:(lia)).
    pose proof (Nat.mod_upper_bound offset grain ltac:(lia)). nia.
  - pose proof (Nat.div_mod start grain ltac:(lia)).
    pose proof (Nat.mod_upper_bound start grain ltac:(lia)).
    pose proof (Nat.div_mod offset grain ltac:(lia)). nia.
Qed.

(* Clipping the request keeps all returned offsets inside the same bounded
   window and never selects a byte at or beyond the authenticated EOF. *)
Theorem clipped_short_read_stays_inside_eof grain start eof requested i :
  0 < grain -> requested <= grain -> i < Nat.min (eof - start) requested ->
  start + i < eof /\ start / grain <= (start + i) / grain <= S (start / grain).
Proof.
  intros G W I.
  pose proof (Nat.le_min_l (eof - start) requested).
  pose proof (Nat.le_min_r (eof - start) requested).
  split; [lia|]. apply short_read_touches_at_most_two_chunks with (width := requested); lia.
Qed.

(* Bindings pair a handle with its exact live generation. Only releasing
   the last binding removes the view; withdrawal removes every binding. *)
Definition live_read_handle := (nat * nat)%type.

Definition close_read_handle (handle : nat) (bindings : list live_read_handle) :=
  filter (fun binding => negb (Nat.eqb (fst binding) handle)) bindings.

Theorem close_read_handle_preserves_other_binding handle other generation bindings :
  other <> handle ->
  In (other, generation) bindings ->
  In (other, generation) (close_read_handle handle bindings).
Proof.
  intros Different Live. apply filter_In. split; [exact Live|].
  simpl. now rewrite (proj2 (Nat.eqb_neq _ _) Different).
Qed.

Theorem close_read_handle_removes_all_generations handle generation bindings :
  ~ In (handle, generation) (close_read_handle handle bindings).
Proof. intro H. apply filter_In in H as [_ H]. now simpl in H; rewrite Nat.eqb_refl in H. Qed.

(* The primary has its own slot. Attaching or withdrawing a primary view
   cannot spend or replace any attached dataset's view. *)
Definition primary_slot {View : Type} (next : option View)
    (views : option View * list View) := (next, snd views).

Theorem primary_slot_preserves_attached_views {View : Type} next views :
  @primary_slot View next views = (next, snd views).
Proof. reflexivity. Qed.

Definition admit_primary_inode inode (views : list nat * list nat) :=
  if length (fst views) <? 2 then (fst views ++ (inode :: nil), snd views) else views.

Theorem primary_inode_admission_keeps_attached_budget inode views :
  snd (admit_primary_inode inode views) = snd views /\
  (length (fst views) <= 2 -> length (fst (admit_primary_inode inode views)) <= 2).
Proof.
  unfold admit_primary_inode. destruct (length (fst views) <? 2) eqn:B;
    split; try reflexivity; simpl; try tauto.
  rewrite length_app. simpl. apply Nat.ltb_lt in B. lia.
Qed.

Theorem primary_inode_withdrawal_preserves_peer rewritten peer :
  rewritten <> peer -> filter (fun inode => negb (rewritten =? inode)) (rewritten :: peer :: nil) = (peer :: nil).
Proof. intro H. simpl. rewrite Nat.eqb_refl, (proj2 (Nat.eqb_neq _ _) H). reflexivity. Qed.

Definition revoke_dataset_views (dataset : nat) (views : list (nat * nat)) :=
  filter (fun view => negb (Nat.eqb (fst view) dataset)) views.

Theorem scoped_withdrawal_keeps_only_other_datasets dataset scope inode views :
  In (scope, inode) (revoke_dataset_views dataset views) <->
  In (scope, inode) views /\ scope <> dataset.
Proof.
  unfold revoke_dataset_views. rewrite filter_In. simpl.
  now rewrite negb_true_iff, Nat.eqb_neq.
Qed.

(* One atomic word selects the pin state and the physical generation. An
   owner-selected lease is exclusive; detached readers share at most two
   slots. A reuse step requires an empty pin state. *)
Inductive pin_state := Free | One | Two | Exclusive.

Definition acquire_detached (state : pin_state) : option pin_state :=
  match state with Free => Some One | One => Some Two | _ => None end.

Inductive pin_step : (nat * pin_state) -> (nat * pin_state) -> Prop :=
| pin_detached g before after : acquire_detached before = Some after ->
    pin_step (g, before) (g, after)
| pin_exclusive g : pin_step (g, Free) (g, Exclusive)
| drop_one g : pin_step (g, One) (g, Free)
| drop_of_two g : pin_step (g, Two) (g, One)
| drop_exclusive g : pin_step (g, Exclusive) (g, Free)
| advance_generation g : pin_step (g, Free) (S g, Free).

Theorem live_pins_exclude_generation_advance before after :
  pin_step before after -> snd before <> Free -> fst before = fst after.
Proof. destruct 1; simpl; congruence. Qed.

Theorem release_of_one_does_not_allow_reuse g :
  ~ pin_step (g, One) (S g, Free).
Proof.
  intro H. assert (One <> Free) as Occupied by discriminate.
  pose proof (live_pins_exclude_generation_advance _ _ H Occupied) as E.
  simpl in E. lia.
Qed.

Theorem detached_cannot_join_exclusive_or_exceed_two :
  acquire_detached Exclusive = None /\ acquire_detached Two = None.
Proof. now split. Qed.

(* The scrub-specific caller keeps the owner through selection and join.
   Only an ordinary read-only Pool with a read-only singleton member uses
   the shared transition; receipt and frame checks are unchanged. *)
Definition scrub_uses_shared pool_ro member_ro rebuild_only :=
  pool_ro && member_ro && negb rebuild_only.

Theorem shared_scrub_requires_read_only_authority pool_ro member_ro rebuild_only :
  scrub_uses_shared pool_ro member_ro rebuild_only = true ->
  pool_ro = true /\ member_ro = true /\ rebuild_only = false.
Proof.
  unfold scrub_uses_shared. rewrite !andb_true_iff, negb_true_iff. tauto.
Qed.

Theorem held_shared_scrub_leaves_one_peer_slot g :
  pin_step (g, One) (g, Two) /\ acquire_detached Two = None.
Proof. split; [apply pin_detached |]; reflexivity. Qed.

(* The owner selects published locations. The pinned positions supply a
   strict receipt and the whole allocation before any block is returned. *)
Definition deferred_receipt_read published pinned receipt_ok digest_ok payload_ok :=
  published && pinned && receipt_ok && digest_ok && payload_ok.

Theorem deferred_read_requires_exact_receipt_and_payload published pinned receipt digest payload :
  deferred_receipt_read published pinned receipt digest payload = true ->
  published = true /\ pinned = true /\ receipt = true /\ digest = true /\ payload = true.
Proof. unfold deferred_receipt_read. rewrite !andb_true_iff. tauto. Qed.

Print Assumptions deferred_read_requires_exact_receipt_and_payload.

(* The same proof applies to a clean standalone range entirely within one
   verified allocation. A refusal supplies no detached bytes; the guarded
   reader still decides the result under its original policy. *)
Definition deferred_volume_range clean single published pinned receipt digest payload
    (start count : nat) (body : list nat) :=
  if clean && single && deferred_receipt_read published pinned receipt digest payload
     && (start + count <=? length body)
  then Some (firstn count (skipn start body)) else None.

Theorem deferred_range_requires_a_whole_verified_allocation
    clean single published pinned receipt digest payload start count body bytes :
  deferred_volume_range clean single published pinned receipt digest payload start count body = Some bytes ->
  clean = true /\ single = true /\ published = true /\ pinned = true /\
  receipt = true /\ digest = true /\ payload = true /\
  bytes = firstn count (skipn start body).
Proof.
  unfold deferred_volume_range.
  destruct (_ && _) eqn:E; [|discriminate].
  intro H. inversion H; subst bytes.
  rewrite !andb_true_iff in E.
  destruct E as [[[C S] R] _].
  apply deferred_read_requires_exact_receipt_and_payload in R. tauto.
Qed.

Print Assumptions deferred_range_requires_a_whole_verified_allocation.

(* Dropping the payload read lease does not grant authority to seal the
   append. Its prepared bytes can be used only with the same live image
   and the same birth, including after an intervening reuse. *)
Definition admit_append_tail (read_ok : bool) (captured_birth live_birth : nat)
    (same_image : bool) :=
  read_ok && (captured_birth =? live_birth) && same_image.

Theorem append_tail_requires_verified_read_and_live_birth ok captured live current :
  admit_append_tail ok captured live current = true ->
  ok = true /\ captured = live /\ current = true.
Proof.
  unfold admit_append_tail. rewrite !andb_true_iff, Nat.eqb_eq. intuition.
Qed.

Theorem leased_append_read_then_reuse_refuses generation :
  pin_step (generation, Exclusive) (generation, Free) /\
  pin_step (generation, Free) (S generation, Free) /\
  admit_append_tail true generation (S generation) true = false.
Proof.
  split; [apply drop_exclusive|]. split; [apply advance_generation|].
  unfold admit_append_tail.
  assert (E : (generation =? S generation) = false) by (apply Nat.eqb_neq; lia).
  now rewrite E.
Qed.

(* The volume and filesystem consume the same two units, not separate
   budgets. Releasing either reader cannot make the address reusable. *)
Theorem two_shared_readers_keep_generation g :
  pin_step (g, Free) (g, One) /\
  pin_step (g, One) (g, Two) /\
  pin_step (g, Two) (g, One) /\
  (forall after, pin_step (g, One) after -> fst after = g).
Proof.
  split; [apply pin_detached; reflexivity|].
  split; [apply pin_detached; reflexivity|].
  split; [apply drop_of_two|].
  intros after Step. inversion Step; reflexivity.
Qed.

(* A volume plan binds the root's expected digest and the complete span
   length before selecting one address. Edited, unsupported or unpinned reads
   still use the owner, even when a cached mapping exists. *)
Definition admit_volume_span (unedited single pinned digest length : bool) :=
  andb unedited (andb single (andb pinned (andb digest length))).

Theorem volume_span_requires_unedited_exact_lease unedited single pinned digest length :
  admit_volume_span unedited single pinned digest length = true ->
  unedited = true /\ single = true /\ pinned = true /\ digest = true /\ length = true.
Proof. unfold admit_volume_span; now repeat rewrite Bool.andb_true_iff. Qed.

(* The verified leaf gives the distance between two consecutive spans.
   A one-block hole contributes zeros only after both allocations verify. *)
Definition read_volume_pair (block gap : nat)
    (first second : option (list nat)) : option (list nat) :=
  if Nat.eqb gap 0 || Nat.eqb gap block then
    match first, second with
    | Some a, Some b => Some (a ++ repeat 0 gap ++ b)
    | _, _ => None
    end
  else None.

Theorem volume_pair_returns_both_in_order block gap first second bytes :
  read_volume_pair block gap first second = Some bytes ->
  exists a b, (gap = 0 \/ gap = block) /\ first = Some a /\ second = Some b /\
    bytes = a ++ repeat 0 gap ++ b.
Proof.
  unfold read_volume_pair.
  destruct (Nat.eqb gap 0 || Nat.eqb gap block) eqn:Bound; [|discriminate].
  apply Bool.orb_true_iff in Bound.
  destruct Bound as [Bound|Bound]; apply PeanoNat.Nat.eqb_eq in Bound;
    destruct first, second; try discriminate; intro H; injection H as <-;
    do 2 eexists; repeat split; auto.
Qed.

(* The export fixes the dirty overlay during the read. Each side of the
   boundary must have a verified allocation and no overlapping edit. *)
Definition read_across_volume_leaves block gap (left_clean right_clean : bool)
    (left right : option (list nat)) : option (list nat) :=
  if left_clean && right_clean && (gap <=? 2 * block) then
    match left, right with
    | Some a, Some b => Some (a ++ repeat 0 gap ++ b)
    | _, _ => None
    end
  else None.

Theorem cross_leaf_read_requires_both_exact_clean_slices block gap lc rc left right bytes :
  read_across_volume_leaves block gap lc rc left right = Some bytes ->
  exists a b, lc = true /\ rc = true /\ gap <= 2 * block /\
    left = Some a /\ right = Some b /\ bytes = a ++ repeat 0 gap ++ b.
Proof.
  unfold read_across_volume_leaves.
  destruct lc, rc; simpl; try discriminate.
  destruct (gap <=? block + (block + 0)) eqn:Bound; try discriminate.
  apply Nat.leb_le in Bound.
  destruct left as [a|], right as [b|]; try discriminate.
  intro H. injection H as <-. exists a, b. repeat split; lia.
Qed.

(* The export borrow fixes the staged block until the read finishes.
   No bytes are returned unless the rest of the request is unedited and
   covered by one authenticated allocation. *)
Inductive staged_read_block := StagedBytes (bytes : list nat) | StagedZero.
Definition staged_read_bytes block (edit : staged_read_block) :=
  match edit with StagedBytes bytes => bytes | StagedZero => repeat 0 block end.

Definition read_staged_leading_block block (rest_unedited : bool)
    (edit : staged_read_block) (committed : option (list nat)) :=
  match rest_unedited, committed with
  | true, Some bytes => Some (staged_read_bytes block edit ++ bytes)
  | _, _ => None
  end.

Theorem staged_read_requires_exact_unedited_remainder block clean edit committed bytes :
  read_staged_leading_block block clean edit committed = Some bytes ->
  exists rest, clean = true /\ committed = Some rest /\
    bytes = staged_read_bytes block edit ++ rest.
Proof.
  destruct clean, committed; try discriminate.
  intro H. injection H as <-. now eexists.
Qed.

(* A non-leading edit replaces exactly its own block in the authenticated
   allocation slice. Reject a second edit or a range outside the slice. *)
Definition read_with_staged_overlay block offset (only_edit : bool)
    (edit : staged_read_block) (committed : option (list nat)) :=
  match committed with
  | Some bytes =>
      let patch := staged_read_bytes block edit in
      if only_edit && (length patch =? block) && (offset + block <=? length bytes)
      then Some (firstn offset bytes ++ patch ++ skipn (offset + block) bytes)
      else None
  | None => None
  end.

Theorem staged_overlay_preserves_authenticated_bytes_outside_block block offset one edit committed bytes :
  read_with_staged_overlay block offset one edit committed = Some bytes ->
  exists base, committed = Some base /\ one = true /\
    length bytes = length base /\
    bytes = firstn offset base ++ staged_read_bytes block edit ++ skipn (offset + block) base.
Proof.
  unfold read_with_staged_overlay. destruct committed as [base|]; [|discriminate].
  destruct (_ && _) eqn:Bound; [|discriminate].
  apply andb_true_iff in Bound as [Check Inside].
  apply andb_true_iff in Check as [One Len].
  apply Nat.eqb_eq in Len. apply Nat.leb_le in Inside.
  intro H. injection H as <-. exists base. repeat split; auto.
  rewrite !length_app, length_firstn, length_skipn, Len. lia.
Qed.

(* The export's ordered map supplies two distinct block offsets. Both edits
   stay inside the same verified slice; neither can replace bytes of the other. *)
Definition read_with_two_staged_blocks block first second a b
    (committed : option (list nat)) :=
  match committed with
  | Some bytes =>
      let x := staged_read_bytes block a in
      let y := staged_read_bytes block b in
      if (first + block <=? second) && (second + block <=? length bytes) &&
         (length x =? block) && (length y =? block)
      then Some (firstn first bytes ++ x ++
                 firstn (second - (first + block)) (skipn (first + block) bytes) ++
                 y ++ skipn (second + block) bytes)
      else None
  | None => None
  end.

Theorem two_staged_blocks_keep_exact_unedited_bytes block first second a b committed bytes :
  read_with_two_staged_blocks block first second a b committed = Some bytes ->
  exists base, committed = Some base /\ first + block <= second /\
    length bytes = length base /\
    bytes = firstn first base ++ staged_read_bytes block a ++
            firstn (second - (first + block)) (skipn (first + block) base) ++
            staged_read_bytes block b ++ skipn (second + block) base.
Proof.
  unfold read_with_two_staged_blocks. destruct committed as [base|]; [|discriminate].
  destruct (_ && _) eqn:Bound; [|discriminate].
  apply andb_true_iff in Bound as [Check Y].
  apply andb_true_iff in Check as [Inside X].
  apply andb_true_iff in Inside as [Order End].
  apply Nat.leb_le in Order, End. apply Nat.eqb_eq in X, Y.
  intro H. injection H as <-. exists base. repeat split; auto.
  rewrite !length_app, !length_firstn, !length_skipn, X, Y. lia.
Qed.

Definition replace_read_block {Block : Type} (slot : nat) (block : Block)
    (base : nat -> Block) (index : nat) :=
  if index =? slot then block else base index.

Theorem three_staged_blocks_keep_exact_unedited_bytes {Block : Type}
    (base : nat -> Block) first second third (a b c : Block) :
  first < second -> second < third ->
  let result := replace_read_block third c
    (replace_read_block second b (replace_read_block first a base)) in
  result first = a /\ result second = b /\ result third = c /\
  (forall i, i <> first -> i <> second -> i <> third -> result i = base i).
Proof.
  intros AB BC. cbn. unfold replace_read_block.
  assert (AC : first <> third) by lia.
  assert (NAB : first <> second) by lia.
  assert (NBC : second <> third) by lia.
  apply Nat.eqb_neq in AC, NAB, NBC.
  rewrite AC, NAB, NBC, !Nat.eqb_refl. repeat split.
  intros i X Y Z. apply Nat.eqb_neq in X, Y, Z. now rewrite X, Y, Z.
Qed.

Definition read_cross_leaf_edit block gap offset edit left right :=
  match left, right with
  | Some a, Some b =>
      if ((block <? length a) && (offset + block <=? length a)) ||
         ((block <? length b) && (length a + gap <=? offset))
      then read_with_staged_overlay block offset true edit
             (read_volume_pair block gap (Some a) (Some b))
      else None
  | _, _ => None
  end.

Theorem cross_leaf_edit_requires_two_verified_slices_and_exact_patch
    block gap offset edit left right bytes :
  read_cross_leaf_edit block gap offset edit left right = Some bytes ->
  exists a b, left = Some a /\ right = Some b /\ (gap = 0 \/ gap = block) /\
    let base := a ++ repeat 0 gap ++ b in
    length bytes = length base /\
    bytes = firstn offset base ++ staged_read_bytes block edit ++ skipn (offset + block) base.
Proof.
  destruct left as [a|], right as [b|]; try discriminate.
  unfold read_cross_leaf_edit.
  destruct (_ || _); try discriminate.
  intros H. apply staged_overlay_preserves_authenticated_bytes_outside_block in H.
  destruct H as [base [Pair [_ [Len Bytes]]]].
  apply volume_pair_returns_both_in_order in Pair as [x [y [Gap [X [Y Base]]]]].
  inversion X; inversion Y; subst. exists x, y. repeat split; auto.
Qed.

Definition read_staged_gap block (edit : staged_read_block)
    (left right : option (list nat)) :=
  match left, right with
  | Some a, Some b => read_with_staged_overlay block (length a) true edit
                       (read_volume_pair block block (Some a) (Some b))
  | _, _ => None
  end.

Theorem staged_gap_requires_both_slices block edit left right bytes :
  read_staged_gap block edit left right = Some bytes ->
  exists a b, left = Some a /\ right = Some b /\
    bytes = a ++ staged_read_bytes block edit ++ b.
Proof.
  destruct left as [a|], right as [b|]; try discriminate.
  unfold read_staged_gap, read_volume_pair.
  rewrite Nat.eqb_refl, Bool.orb_true_r.
  intros H. apply staged_overlay_preserves_authenticated_bytes_outside_block in H.
  destruct H as [base [Base [_ [_ Bytes]]]]. injection Base as <-.
  assert (Prefix : firstn (length a) (a ++ repeat 0 block ++ b) = a).
  { rewrite firstn_app, firstn_all, Nat.sub_diag. cbn. now rewrite app_nil_r. }
  assert (Suffix : skipn (length a + block) (a ++ repeat 0 block ++ b) = b).
  { rewrite skipn_app, skipn_all2 by lia.
    replace (length a + block - length a) with block by lia.
    rewrite skipn_app, repeat_length, skipn_all2 by (rewrite ?repeat_length; lia).
    now rewrite Nat.sub_diag. }
  rewrite Prefix, Suffix in Bytes. exists a, b. auto.
Qed.

(* None is an uncovered block; a tombstone is present and supplies zeros.
   The live export is borrowed throughout selection and materialization. *)
Fixpoint read_pending_blocks block (edits : list (option staged_read_block))
    : option (list nat) :=
  match edits with
  | nil => Some nil
  | Some edit :: rest =>
      option_map (app (staged_read_bytes block edit)) (read_pending_blocks block rest)
  | None :: _ => None
  end.

Theorem pending_block_read_requires_exact_coverage block edits bytes :
  read_pending_blocks block edits = Some bytes ->
  exists staged, edits = map Some staged /\
    bytes = concat (map (staged_read_bytes block) staged).
Proof.
  revert bytes. induction edits as [|[edit|] rest IH]; simpl; try discriminate.
  - intros bytes H. injection H as <-. now exists nil.
  - destruct (read_pending_blocks block rest) as [suffix|]; try discriminate.
    intros bytes H. injection H as <-.
    destruct (IH suffix eq_refl) as [staged [Rest Content]].
    exists (edit :: staged). simpl. now rewrite Rest, Content.
Qed.

(* A fully covered local read needs neither a media lease nor owner admission. *)
Definition local_pending_reply (local : bool) block edits :=
  if local then read_pending_blocks block edits else None.

Theorem local_pending_reply_uses_only_admitted_bytes local block edits bytes :
  local_pending_reply local block edits = Some bytes ->
  local = true /\ exists staged, edits = map Some staged /\
    bytes = concat (map (staged_read_bytes block) staged).
Proof.
  destruct local; [|discriminate]. intros H. split; [reflexivity|].
  now apply pending_block_read_requires_exact_coverage.
Qed.

(* Standalone range dispatch uses the same bounded plan as mounted ublk.
   A plan holds the exact leases until materialization. Failed plan/read
   results are not data; the fallback reacquires the guarded Pool path. *)
Section StandaloneRangeDispatch.
Context {Plan Bytes : Type}.
Variable materialize : Plan -> option Bytes.
Variable guarded_read : option Bytes.

Definition may_release_range_owner local multi (plan : option Plan) :=
  match plan with Some _ => local && multi | None => false end.

Definition dispatch_range local multi (plan : option Plan) :=
  if may_release_range_owner local multi plan then
    match plan with
    | Some p => match materialize p with Some bytes => Some bytes | None => guarded_read end
    | None => guarded_read
    end
  else guarded_read.

Theorem standalone_range_release_requires_local_plan local multi plan :
  may_release_range_owner local multi plan = true ->
  local = true /\ multi = true /\ exists p, plan = Some p.
Proof.
  destruct plan; simpl; [|discriminate].
  intros H. apply andb_true_iff in H as [L M]. repeat split; eauto.
Qed.

Theorem failed_standalone_range_plan_uses_guarded_read plan :
  (forall p, plan = Some p -> materialize p = None) ->
  dispatch_range true true plan = guarded_read.
Proof.
  intros H. unfold dispatch_range. destruct plan as [p|]; cbn.
  - now rewrite (H p eq_refl).
  - reflexivity.
Qed.
End StandaloneRangeDispatch.

Print Assumptions standalone_range_release_requires_local_plan.
Print Assumptions failed_standalone_range_plan_uses_guarded_read.

(* A candidate map can describe a child or verified absence. Refusal is
   different from absence; only the same view and exact live birth may use
   the freshly checked node. The positioned verifier and shared pin are
   assumed to implement the existing deferred_receipt_read contract. *)
Definition accept_level_zero_map same_view same_birth fresh valid_shape
    (child : option nat) :=
  if same_view && same_birth && fresh && valid_shape then Some child else None.

Theorem level_zero_map_requires_fresh_live_authority
    view birth fresh shape child answer :
  accept_level_zero_map view birth fresh shape child = Some answer ->
  view = true /\ birth = true /\ fresh = true /\ shape = true /\ answer = child.
Proof.
  unfold accept_level_zero_map.
  destruct (_ && _) eqn:E; [|discriminate].
  rewrite !andb_true_iff in E. intros H. inversion H. tauto.
Qed.

Print Assumptions level_zero_map_requires_fresh_live_authority.

(* The verified map alone can establish that no child is needed. A named
   child needs a fresh verified leaf with a live birth and the same optional
   checksum evidence used by the guarded reader. Verification, pin custody,
   and the atomic paired lookup are premises supplied by the raw member. *)
Definition accept_map_leaf view map_birth map_fresh map_shape
    (child : option nat) leaf_fresh leaf_birth checksum_ok :=
  match accept_level_zero_map view map_birth map_fresh map_shape child with
  | Some None => Some None
  | Some (Some key) =>
      if leaf_fresh && leaf_birth && checksum_ok then Some (Some key) else None
  | None => None
  end.

Theorem named_leaf_needs_current_checked_bytes
    view map_birth map_fresh map_shape child fresh birth checksum key :
  accept_map_leaf view map_birth map_fresh map_shape child fresh birth checksum = Some (Some key) ->
  view = true /\ map_birth = true /\ map_fresh = true /\ map_shape = true /\
  child = Some key /\ fresh = true /\ birth = true /\ checksum = true.
Proof.
  unfold accept_map_leaf.
  destruct (accept_level_zero_map _ _ _ _ _) as [[k|]|] eqn:M; try discriminate.
  destruct (_ && _) eqn:E; [|discriminate]. intros H. inversion H; subst k.
  apply level_zero_map_requires_fresh_live_authority in M.
  rewrite !andb_true_iff in E. intuition congruence.
Qed.

Theorem a_missing_or_bad_leaf_cannot_answer_absence
    view map_birth map_fresh map_shape child fresh birth checksum :
  accept_map_leaf view map_birth map_fresh map_shape child fresh birth checksum = Some None ->
  child = None.
Proof.
  unfold accept_map_leaf.
  destruct (accept_level_zero_map _ _ _ _ _) as [[k|]|] eqn:M; try discriminate.
  - destruct (_ && _); discriminate.
  - intros _. apply level_zero_map_requires_fresh_live_authority in M. intuition.
Qed.

Print Assumptions named_leaf_needs_current_checked_bytes.
Print Assumptions a_missing_or_bad_leaf_cannot_answer_absence.

(* Mounted reads use the same checked walk, but not standalone's deferred
   payload receipt. The borrowed export fixes the dirty overlay and map root
   through the walk. Releasing its raw pin permits reuse, so the owner must
   check both live placements again. An ineligible walk or failed check
   takes the existing mounted path, not a synthetic hole or a stale reply. *)
Inductive mounted_walk_result := ExistingRead | VerifiedHole | CheckPayload.

Definition mounted_walk clean_range same_import append_admitted
    (walk : option (option nat)) : mounted_walk_result :=
  if clean_range && same_import && append_admitted then
    match walk with
    | Some None => VerifiedHole
    | Some (Some _) => CheckPayload
    | None => ExistingRead
    end
  else ExistingRead.

Theorem mounted_walk_refusal_keeps_existing_read clean owner admissible :
  mounted_walk clean owner admissible None = ExistingRead.
Proof. unfold mounted_walk. now destruct (clean && owner && admissible). Qed.

Theorem mounted_walk_uses_only_current_checked_mapping clean owner admissible
    view map_birth map_fresh map_shape child leaf_fresh leaf_birth checksum :
  let walk := accept_map_leaf view map_birth map_fresh map_shape child
                leaf_fresh leaf_birth checksum in
  (mounted_walk clean owner admissible walk = VerifiedHole ->
     clean = true /\ owner = true /\ admissible = true /\ child = None) /\
  (mounted_walk clean owner admissible walk = CheckPayload ->
     clean = true /\ owner = true /\ admissible = true /\
     map_birth = true /\ leaf_birth = true /\ leaf_fresh = true /\ checksum = true).
Proof.
  cbn. unfold mounted_walk.
  destruct (clean && owner && admissible) eqn:E; [|split; discriminate].
  rewrite !andb_true_iff in E.
  destruct (accept_map_leaf _ _ _ _ _ _ _ _) as [[k|]|] eqn:M;
    split; try discriminate; intros _.
  - apply named_leaf_needs_current_checked_bytes in M. tauto.
  - apply a_missing_or_bad_leaf_cannot_answer_absence in M. tauto.
Qed.

Print Assumptions mounted_walk_refusal_keeps_existing_read.
Print Assumptions mounted_walk_uses_only_current_checked_mapping.

(* A clean mounted read can apply the same deferred range rule after
   rechecking the map and its named leaf under the imported owner. The
   receipt and allocation are freshly read under a separate shared pin.
   Failure supplies no detached data; normal guarded reading decides. *)
Definition mounted_deferred_payload walk clean single published pinned
    receipt digest payload start count body : option (list nat) :=
  match walk with
  | CheckPayload => deferred_volume_range clean single published pinned
      receipt digest payload start count body
  | _ => None
  end.

Theorem mounted_deferred_payload_checks_walk_receipt_and_whole_allocation
    walk clean single published pinned receipt digest payload start count body bytes :
  mounted_deferred_payload walk clean single published pinned
    receipt digest payload start count body = Some bytes ->
  walk = CheckPayload /\ clean = true /\ single = true /\ published = true /\
  pinned = true /\ receipt = true /\ digest = true /\ payload = true /\
  bytes = firstn count (skipn start body).
Proof.
  destruct walk; cbn [mounted_deferred_payload]; try discriminate.
  intros H; split; [reflexivity|].
  exact (deferred_range_requires_a_whole_verified_allocation
    clean single published pinned receipt digest payload start count body bytes H).
Qed.

Theorem unreadable_mounted_payload_receipt_supplies_no_detached_data
    walk clean single published pinned digest payload start count body :
  mounted_deferred_payload walk clean single published pinned
    false digest payload start count body = None.
Proof.
  destruct walk; try reflexivity.
  unfold mounted_deferred_payload, deferred_volume_range, deferred_receipt_read.
  now destruct clean, single, published, pinned.
Qed.

Print Assumptions mounted_deferred_payload_checks_walk_receipt_and_whole_allocation.
Print Assumptions unreadable_mounted_payload_receipt_supplies_no_detached_data.

(* The first speculative filesystem manifest and a cold reader each use
   one of the same two units. Neither release alone permits reuse. *)
Theorem speculative_manifest_and_cold_read_share_generation g :
  pin_step (g, Free) (g, One) /\
  pin_step (g, One) (g, Two) /\ acquire_detached Two = None /\
  pin_step (g, Two) (g, One) /\ ~ pin_step (g, One) (S g, Free).
Proof.
  split; [apply pin_detached; reflexivity|].
  split; [apply pin_detached; reflexivity|].
  split; [reflexivity|].
  split; [apply drop_of_two|apply release_of_one_does_not_allow_reuse].
Qed.

(* Both mirror payloads and both receipt observations must agree before
   the plan can lend a layout. Admission compares that exact birth pair
   and the dataset/inode version again after the pins have drained. *)
Definition mirror_overwrite_layout {A : Type}
    pins_drained first_receipts both_payloads last_receipts same_births same_file (layout : A) :=
  if pins_drained && first_receipts && both_payloads && last_receipts && same_births && same_file
  then Some layout else None.

Theorem mirror_overwrite_needs_current_pair_and_file {A : Type}
    drained first payload last births file (layout : A) :
  mirror_overwrite_layout drained first payload last births file layout = Some layout ->
  drained = true /\ first = true /\ payload = true /\ last = true /\ births = true /\ file = true.
Proof. now destruct drained, first, payload, last, births, file. Qed.

Theorem mirror_overwrite_drops_stale_layout {A : Type}
    drained first payload last file (layout : A) :
  mirror_overwrite_layout drained first payload last false file layout = None.
Proof. unfold mirror_overwrite_layout. now rewrite andb_false_r. Qed.

(* The detached manifest is only a layout hint, never a reserved append
   offset. Only a fresh clean layout which fits the append can be reused. *)
Definition mirror_append_admission {A : Type}
    (live_eof : nat) clean current fits (layout : option A) :=
  (live_eof, if clean && current && fits then layout else None).

Theorem mirror_append_uses_live_eof {A : Type} eof clean current fits (layout : option A) :
  fst (mirror_append_admission eof clean current fits layout) = eof.
Proof. reflexivity. Qed.

Theorem mirror_append_drops_changed_predecessor {A : Type} eof clean fits (layout : option A) :
  mirror_append_admission eof clean false fits layout = (eof, None).
Proof. now destruct clean. Qed.

Definition mirror_append_fits (used grain len : nat) :=
  (used =? 0) || (len <=? grain + (grain - used)).

Theorem mirror_append_wider_tail_stays_guarded {A : Type}
    eof used grain len clean current (layout : option A) :
  0 < used -> grain + (grain - used) < len ->
  mirror_append_admission eof clean current (mirror_append_fits used grain len) layout = (eof, None).
Proof.
  intros Hused Hlen.
  assert (used =? 0 = false) as E by (apply Nat.eqb_neq; lia).
  assert (len <=? grain + (grain - used) = false) as F by (apply Nat.leb_gt; lia).
  unfold mirror_append_fits, mirror_append_admission.
  rewrite E, F. now destruct clean, current.
Qed.

Theorem mirror_append_crossing_reuses_current_layout {A : Type}
    eof used grain len (layout : A) :
  grain - used < len <= grain + (grain - used) ->
  mirror_append_admission eof true true (mirror_append_fits used grain len) (Some layout)
  = (eof, Some layout).
Proof.
  intros [_ Hfits]. unfold mirror_append_fits, mirror_append_admission.
  now rewrite (proj2 (Nat.leb_le _ _) Hfits), orb_true_r.
Qed.

(* A buffered append can borrow the immutable layout, not the dirty
   extent or an offset. Its live extent must still grow from that base. *)
Definition mirror_buffered_append {A : Type}
    eof contiguous aligned fits current (layout : option A) :=
  mirror_append_admission eof (contiguous && aligned) current fits layout.

Theorem mirror_buffered_append_refuses_changed_base {A : Type}
    eof contiguous aligned fits (layout : option A) :
  mirror_buffered_append eof contiguous aligned fits false layout = (eof, None).
Proof. apply mirror_append_drops_changed_predecessor. Qed.

Theorem mirror_buffered_append_refuses_other_dirty_ranges {A : Type}
    eof aligned fits current (layout : option A) :
  mirror_buffered_append eof false aligned fits current layout = (eof, None).
Proof. reflexivity. Qed.

(* The existing buffer is a partial grain. The appended suffix may complete
   it and extend into one more grain, but never into a third. *)
Definition mirror_buffered_append_span (used grain len : nat) :=
  (0 <? used) && (used <? grain) && (used + len <=? 2 * grain).

Theorem mirror_buffered_append_span_bounds used grain len :
  mirror_buffered_append_span used grain len = true ->
  0 < used < grain /\ used + len <= 2 * grain.
Proof.
  unfold mirror_buffered_append_span.
  rewrite !andb_true_iff, !Nat.ltb_lt, Nat.leb_le. lia.
Qed.

(* One suffix beginning at committed EOF may borrow the old stored tail.
   The same exact seed and dirty image checks still apply at installation. *)
Definition mirror_sync_tail_growth (used grain len : nat) at_eof stored :=
  at_eof && stored && (0 <? used) && (0 <? len) && (used + len <=? 2 * grain).

Theorem mirror_sync_tail_growth_touches_at_most_two_chunks used grain len at_eof stored :
  mirror_sync_tail_growth used grain len at_eof stored = true ->
  at_eof = true /\ stored = true /\ 0 < used /\ 0 < len /\ used + len <= 2 * grain.
Proof.
  unfold mirror_sync_tail_growth.
  rewrite !andb_true_iff, !Nat.ltb_lt, Nat.leb_le. tauto.
Qed.

(* Buffered positioned admission retains only the committed layout.
   Recheck EOF, the only dirty extent, strict overlap, and the two-chunk
   bound under the owner using the stored grain. *)
Definition mirror_buffered_overwrite {A : Type}
    same_eof one_extent current (grain lo hi dirty_lo dirty_hi : nat) (layout : A) :=
  if same_eof && one_extent && current && (lo <? dirty_hi) && (dirty_lo <? hi) &&
    (Nat.pred (Nat.max hi dirty_hi) / grain <=? Nat.min lo dirty_lo / grain + 1)
  then Some layout else None.

Theorem mirror_buffered_overwrite_requires_live_overlap {A : Type}
    same_eof one_extent current grain lo hi dirty_lo dirty_hi (layout : A) :
  mirror_buffered_overwrite same_eof one_extent current grain lo hi dirty_lo dirty_hi layout = Some layout ->
  same_eof = true /\ one_extent = true /\ current = true /\
  lo < dirty_hi /\ dirty_lo < hi /\
  Nat.pred (Nat.max hi dirty_hi) / grain <= Nat.min lo dirty_lo / grain + 1.
Proof.
  unfold mirror_buffered_overwrite.
  destruct (_ && _) eqn:ok; try discriminate.
  rewrite !andb_true_iff, !Nat.ltb_lt, Nat.leb_le in ok. tauto.
Qed.

(* An inherited layout can accompany a whole-chunk replacement only.
   Revalidate the dirty image and manifest independently. A prepared
   encoding is not the selected checkpoint or an fsync acknowledgement. *)
Definition mirror_sync_layout {A : Type} same_eof whole replacement_current birth_current (layout : A) :=
  if same_eof && whole && replacement_current && birth_current then Some layout else None.

Theorem mirror_sync_reuse_requires_current_replacement {A : Type}
    eof whole current birth (layout : A) :
  mirror_sync_layout eof whole current birth layout = Some layout ->
  eof = true /\ whole = true /\ current = true /\ birth = true.
Proof. now destruct eof, whole, current, birth. Qed.

Theorem mirror_sync_stale_image_cannot_supply_layout {A : Type}
    eof whole birth (layout : A) :
  mirror_sync_layout eof whole false birth layout = None.
Proof. unfold mirror_sync_layout. now repeat rewrite andb_false_r. Qed.

(* A detached partial edit cannot install a seed unless its receipt matches
   the selected manifest row, and both physical births and the dirty image
   are still current under the owner. *)
Definition mirror_sync_seed {A : Type} row_generation both_payloads current_births current_dirty (seed : A) :=
  if row_generation && both_payloads && current_births && current_dirty then Some seed else None.

Theorem mirror_sync_seed_requires_exact_inputs {A : Type}
    generation payloads births dirty (seed : A) :
  mirror_sync_seed generation payloads births dirty seed = Some seed ->
  generation = true /\ payloads = true /\ births = true /\ dirty = true.
Proof. now destruct generation, payloads, births, dirty. Qed.

(* The two-chunk encoder may produce a candidate only with both seeds.
   No successful side escapes when its peer refuses or ages out. *)
Definition mirror_sync_seed_pair {A : Type} (left right : option A) :=
  match left, right with
  | Some l, Some r => Some (l, r)
  | _, _ => None
  end.

Theorem mirror_sync_pair_needs_both_seeds {A : Type} left right (l r : A) :
  mirror_sync_seed_pair left right = Some (l, r) -> left = Some l /\ right = Some r.
Proof. now destruct left, right; simpl; intros E; try discriminate; inversion E. Qed.

(* In a mixed pair the manifest proves a hole, not a missing or
   unreadable payload. The same row must still be a hole at installation. *)
Definition mirror_sync_hole {A : Type} same_manifest still_hole (zero_seed : A) :=
  if same_manifest && still_hole then Some zero_seed else None.

Theorem mirror_sync_missing_data_cannot_supply_a_hole {A : Type}
    same_manifest (zero_seed : A) :
  mirror_sync_hole same_manifest false zero_seed = None.
Proof. now destruct same_manifest. Qed.

(* Second-pass FUSE verification uses one slot unless an online checkpoint
   is due. Only its admission changes, not what the pinned reads verify. *)
Definition acquire_predecessor (checkpoint_due : bool) (pins : pin_state) :=
  if checkpoint_due then
    match pins with Free => Some Exclusive | _ => None end
  else acquire_detached pins.

Theorem predecessor_pin_keeps_checkpoint_exclusive :
  acquire_predecessor false One = Some Two /\
  acquire_predecessor true One = None /\
  acquire_predecessor true Free = Some Exclusive /\
  acquire_detached Exclusive = None.
Proof. repeat split; reflexivity. Qed.

(* Standalone admission: the same gate covers new detached or guarded
   reads and continuations that issue more media I/O. A closed turn does
   not cancel already admitted I/O. *)
Inductive checkpoint_turn := OpenTurn | DrainTurn.

Inductive turn_step : (checkpoint_turn * (nat * pin_state)) ->
                      (checkpoint_turn * (nat * pin_state)) -> Prop :=
| turn_open_step before after : pin_step before after ->
    turn_step (OpenTurn, before) (OpenTurn, after)
| reserve_turn g pins : turn_step (OpenTurn, (g, pins)) (DrainTurn, (g, pins))
| turn_drop_shared g : turn_step (DrainTurn, (g, Two)) (DrainTurn, (g, One))
| turn_drop_last g : turn_step (DrainTurn, (g, One)) (DrainTurn, (g, Free))
| turn_drop_exclusive g : turn_step (DrainTurn, (g, Exclusive)) (DrainTurn, (g, Free))
| turn_checkpoint g : turn_step (DrainTurn, (g, Free)) (OpenTurn, (S g, Free))
| turn_refuse g : turn_step (DrainTurn, (g, Free)) (OpenTurn, (g, Free)).

Definition drain_remaining (pins : pin_state) : nat :=
  match pins with Free => 0 | One | Exclusive => 1 | Two => 2 end.

Theorem no_pin_turnover_during_reserved_turn g pins next :
  turn_step (DrainTurn, (g, pins)) next ->
  if fst next is DrainTurn then
    fst (snd next) = g /\ drain_remaining (snd (snd next)) < drain_remaining pins
  else pins = Free /\ snd (snd next) = Free.
Proof. intro H. inversion H; subst; simpl; auto with arith. Qed.

Print Assumptions no_pin_turnover_during_reserved_turn.

(* A clean FLUSH needs a real member barrier. It must not enter
   during an older reservation, even while the last reader is pinned.
   This does not cancel a barrier that had already acquired the owner. *)
Definition defer_clean_flush clean turn :=
  match clean, turn with
  | true, DrainTurn => true
  | _, _ => false
  end.

Theorem drain_defers_new_clean_barriers g pins next :
  turn_step (DrainTurn, (g, pins)) next ->
  defer_clean_flush true DrainTurn = true /\
  (defer_clean_flush true (fst next) = true <-> fst next = DrainTurn).
Proof. intro H. inversion H; subst; simpl; intuition discriminate. Qed.

Theorem withdrawn_turn_admits_clean_barrier :
  defer_clean_flush true OpenTurn = false.
Proof. reflexivity. Qed.

(* A verified hole reply is terminal: it carries neither another member
   read nor another pin, and validates the current map under the owner. *)
Definition completed_hole_during_drain exact_owner exact_root exact_births hole len :=
  if exact_owner && exact_root && exact_births && hole
  then Some (repeat 0 len) else None.

Theorem completed_hole_requires_current_absence owner root births hole len bytes :
  completed_hole_during_drain owner root births hole len = Some bytes ->
  owner = true /\ root = true /\ births = true /\ hole = true /\ bytes = repeat 0 len.
Proof. now destruct owner, root, births, hole; simpl; intros E; inversion E. Qed.

(* The owner decides reentry. A snapshot of the turn before obtaining
   the owner cannot rule out a terminal hole or authorize new media I/O. *)
Definition map_reentry (closed : bool) (hole : option (list nat)) :=
  if closed then match hole with
                  | Some bytes => (Some bytes, false)
                  | None => (None, false)
                  end
  else (None, true).

Theorem closed_map_reentry_returns_only_terminal_bytes hole :
  map_reentry true hole = (hole, false).
Proof. now destruct hole. Qed.

(* A crossing hole requires proof of absence on each side, including
   any parent that proves a child is absent. *)
Definition completed_crossing_hole owner root left_birth right_birth left_hole right_hole len :=
  completed_hole_during_drain owner root (left_birth && right_birth) (left_hole && right_hole) len.

Theorem completed_crossing_hole_needs_both_sides owner root lb rb lh rh len bytes :
  completed_crossing_hole owner root lb rb lh rh len = Some bytes ->
  lb = true /\ rb = true /\ lh = true /\ rh = true.
Proof.
  unfold completed_crossing_hole. intros H.
  apply completed_hole_requires_current_absence in H.
  rewrite !andb_true_iff in H. tauto.
Qed.

(* An expired reservation may be withdrawn, but not install or revoke.
   The initiating writer makes at most one new admission after its turn. *)
Definition expire_turn (g : nat) (pins : pin_state) := (OpenTurn, (g, pins)).

Theorem expired_turn_preserves_custody g pins :
  snd (expire_turn g pins) = (g, pins).
Proof. reflexivity. Qed.

Print Assumptions expired_turn_preserves_custody.

(* Data writes and zero-range edits share the admission rule. A space
   refusal has not staged an edit. The checkpoint turn must finish before
   the unchanged request can be readmitted once against the current inventory. *)
Inductive edit_admission := EditAdmitted | EditNoSpace | EditFailed.
Inductive turn_outcome := NoTurn | TurnExpired | TurnFailed | TurnFinished.

Definition retry_admission (first : edit_admission) (due : bool)
    (turn : turn_outcome) : bool :=
  match first, due, turn with
  | EditNoSpace, true, TurnFinished => true
  | _, _, _ => false
  end.

Theorem retry_requires_space_refusal_and_finished_turn first due turn :
  retry_admission first due turn = true <->
    first = EditNoSpace /\ due = true /\ turn = TurnFinished.
Proof.
  destruct first, due, turn; simpl; split; try discriminate; try tauto;
    intros [H [D T]]; discriminate.
Qed.

Theorem expired_turn_does_not_readmit_edit first due :
  retry_admission first due TurnExpired = false.
Proof. now destruct first, due. Qed.

(* Selection may finish after the admission deadline. The inventory is
   already selected; expiry only withholds admission of the unstaged edit. *)
Definition settled_checkpoint (inventory : nat) (expired : bool) :=
  (inventory, if expired then TurnExpired else TurnFinished).

Theorem late_checkpoint_preserves_selection_without_readmitting inventory first due :
  fst (settled_checkpoint inventory true) = inventory /\
  retry_admission first due (snd (settled_checkpoint inventory true)) = false.
Proof. simpl. split; [reflexivity|apply expired_turn_does_not_readmit_edit]. Qed.

Print Assumptions retry_requires_space_refusal_and_finished_turn.
Print Assumptions expired_turn_does_not_readmit_edit.

(* A current-format indexed record has one contiguous header, payload and
   framing range. The platform distributes a complete positioned read into
   the two supplied buffers in order. A short transfer supplies no frame. *)
Section GatherFrame.
  Context {Byte : Type}.
  Variable verify : list Byte -> list Byte -> bool.

  Definition accept_gather (header tail : list Byte) (transferred : nat) :=
    Nat.eqb transferred (length header + length tail) && verify header tail.

  Theorem gather_matches_split_on_complete_transfer header tail :
    accept_gather header tail (length (header ++ tail)) = verify header tail.
  Proof. now unfold accept_gather; rewrite app_length, Nat.eqb_refl. Qed.

  Theorem short_gather_never_reaches_verification header tail n :
    n < length (header ++ tail) -> accept_gather header tail n = false.
  Proof.
    rewrite app_length. unfold accept_gather.
    intros H. destruct (Nat.eqb n (length header + length tail)) eqn:E; [|reflexivity].
    apply Nat.eqb_eq in E. lia.
  Qed.
End GatherFrame.

Print Assumptions gather_matches_split_on_complete_transfer.
Print Assumptions short_gather_never_reaches_verification.

(* The Store and the captured source share the same open member. An
   admitted lease retains it independently of later drops of the owner or
   source. File identity is distinct from authority to use its raw range. *)
Definition capture_member (member : nat) (eligible : bool) :=
  if eligible then Some member else None.

Definition admit_member (source : option nat) (current_generation : bool)
    (pins : pin_state) :=
  match source, current_generation, acquire_detached pins with
  | Some member, true, Some next => Some (member, next)
  | _, _, _ => None
  end.

Theorem admitted_read_keeps_open_member member eligible current pins leased next :
  admit_member (capture_member member eligible) current pins = Some (leased, next) ->
  leased = member /\ eligible = true /\ current = true /\ acquire_detached pins = Some next.
Proof.
  unfold capture_member, admit_member.
  destruct eligible, current, (acquire_detached pins); try discriminate.
  intro H. inversion H. auto.
Qed.

Print Assumptions admitted_read_keeps_open_member.

(* Expiry returns the existing refusal without reacquiring the owner.
   Observation of free pins is relevant only before that deadline. *)
Definition reacquire_after_pin_wait (expired : bool) := negb expired.

Theorem expired_pin_wait_needs_no_owner g pins :
  reacquire_after_pin_wait true = false /\
  expire_turn g pins = (OpenTurn, (g, pins)).
Proof. now split. Qed.

(* A wakeup is not an owner grant. A checkpoint can begin only after
   owner admission before expiry, with all read pins drained. *)
Definition begin_reserved_checkpoint (owner : bool) (now deadline : nat)
    (pins : pin_state) : bool :=
  match owner, pins with
  | true, Free => (now <? deadline)%nat
  | _, _ => false
  end.

Theorem reserved_checkpoint_requires_timely_owner owner now deadline pins :
  begin_reserved_checkpoint owner now deadline pins = true ->
  owner = true /\ (now < deadline)%nat /\ pins = Free.
Proof.
  destruct owner, pins; try discriminate.
  intros H. apply Nat.ltb_lt in H. auto.
Qed.

(* The export fixes the staged patch. Apply it only to an accepted slice
   of the same freshly verified allocation. *)
Definition deferred_staged_range fixed single published pinned receipt digest payload
    start count body (patch : list nat -> list nat) :=
  option_map patch (deferred_volume_range
    fixed single published pinned receipt digest payload start count body).

Theorem deferred_staged_range_verifies_before_overlay
    fixed single published pinned receipt digest payload start count body patch result :
  deferred_staged_range fixed single published pinned receipt digest payload start count body patch = Some result ->
  fixed = true /\ single = true /\ published = true /\ pinned = true /\
  receipt = true /\ digest = true /\ payload = true /\
  result = patch (firstn count (skipn start body)).
Proof.
  unfold deferred_staged_range.
  destruct (deferred_volume_range fixed single published pinned receipt digest payload start count body)
    as [bytes|] eqn:H; [|discriminate].
  intros R. injection R as <-.
  apply deferred_range_requires_a_whole_verified_allocation in H.
  destruct H as (A & B & C & D & E & F & G & ->). now repeat split.
Qed.

(* One pin protects two published allocations. No pair reply is assembled
   unless both exact receipts and whole bodies pass the existing verifier. *)
Definition deferred_receipt_pair pinned left_published left_receipt left_digest left_body
    right_published right_receipt right_digest right_body :=
  deferred_receipt_read left_published pinned left_receipt left_digest left_body &&
  deferred_receipt_read right_published pinned right_receipt right_digest right_body.

Theorem deferred_pair_checks_both_allocations pinned lp lr ld lb rp rr rd rb :
  deferred_receipt_pair pinned lp lr ld lb rp rr rd rb = true ->
  pinned = true /\ (lp = true /\ lr = true /\ ld = true /\ lb = true) /\
  (rp = true /\ rr = true /\ rd = true /\ rb = true).
Proof.
  unfold deferred_receipt_pair. rewrite andb_true_iff.
  intros [L R]. apply deferred_read_requires_exact_receipt_and_payload in L, R. tauto.
Qed.

(* The same-leaf caller supplies two ordered slices after its map check.
   No slice, including an inserted hole, is sent on partial verification. *)
Definition same_leaf_receipt_reply map_ok pair_ok (left hole right : list nat) :=
  if map_ok && pair_ok then Some (left ++ hole ++ right) else None.

Theorem same_leaf_receipt_reply_requires_both_checks map_ok pair_ok left hole right reply :
  same_leaf_receipt_reply map_ok pair_ok left hole right = Some reply ->
  map_ok = true /\ pair_ok = true /\ reply = left ++ hole ++ right.
Proof. destruct map_ok, pair_ok; simpl; intros H; inversion H; auto. Qed.

(* A missing child is not a hole unless the parent that proves its
   absence is still current, along with the authenticated root. *)
Definition two_level_read_current root_current interior_current leaf_current :=
  root_current && interior_current && leaf_current.

Theorem two_level_read_checks_each_observed_birth root interior leaf :
  two_level_read_current root interior leaf = true ->
  root = true /\ interior = true /\ leaf = true.
Proof. unfold two_level_read_current. rewrite !andb_true_iff. tauto. Qed.

(* Releasing the walk pin allows reuse. The owner checks every observed
   interior birth, even on a path that ended with an absent child. *)
Definition bounded_volume_walk_current (level budget : nat) root leaf (interior : list bool) :=
  (level <=? budget) && root && forallb (fun current => current) interior && leaf.

Theorem bounded_volume_walk_checks_all_observed_births level budget root leaf interior :
  bounded_volume_walk_current level budget root leaf interior = true ->
  level <= budget /\ root = true /\ (forall node, In node interior -> node = true) /\ leaf = true.
Proof.
  unfold bounded_volume_walk_current. rewrite !andb_true_iff, Nat.leb_le, forallb_forall.
  tauto.
Qed.

(* The two-path plan is a refinement only when both leaves and all their
   observed ancestors are current. Otherwise the guarded reader decides. *)
Definition two_leaf_payload_admission used budget root interior left right :=
  bounded_volume_walk_current used budget root (left && right) interior.

Theorem two_leaf_payload_admission_requires_both_leaves used budget root interior left right :
  two_leaf_payload_admission used budget root interior left right = true ->
  used <= budget /\ root = true /\ (forall node, In node interior -> node = true) /\
  left = true /\ right = true.
Proof.
  unfold two_leaf_payload_admission. intros H.
  apply bounded_volume_walk_checks_all_observed_births in H.
  destruct H as (A & B & C & LR). apply andb_true_iff in LR. tauto.
Qed.

(* The mounted singleton metadata walk may cover two leaves. It
   changes neither the byte cap nor receipt admission: only a supported
   payload pair with both receipts checked under the owner can detach. *)
Definition mounted_split_read len cap used budget root interior left right pair receipts :=
  (len <=? cap) && two_leaf_payload_admission used budget root interior left right
  && pair && receipts.

Theorem mounted_split_read_requires_births_and_receipts len cap used budget root interior left right pair receipts :
  mounted_split_read len cap used budget root interior left right pair receipts = true ->
  len <= cap /\ used <= budget /\ root = true /\ (forall node, In node interior -> node = true) /\
  left = true /\ right = true /\ pair = true /\ receipts = true.
Proof.
  unfold mounted_split_read. rewrite !andb_true_iff, Nat.leb_le.
  intros [[[Hsize Hwalk] Hpair] Hreceipts].
  apply two_leaf_payload_admission_requires_both_leaves in Hwalk. tauto.
Qed.

(* The local zero/discard plan spans at most a leaf's worth of blocks,
   even when starting inside a leaf. It can therefore use two paths. *)
Definition bounded_volume_zero (offset count leaf : nat) :=
  (offset <? leaf) && (0 <? count) && (count <=? leaf).

Theorem bounded_volume_zero_touches_at_most_two_leaves offset count leaf :
  bounded_volume_zero offset count leaf = true ->
  0 < count /\ offset + count <= 2 * leaf.
Proof.
  unfold bounded_volume_zero.
  rewrite !andb_true_iff, !Nat.ltb_lt, Nat.leb_le. lia.
Qed.

(* Padding is supplied only by a checked absent edge, never a failed
   read. A verified allocation retains its position in the reply. *)
Definition absent_leaf_payload_reply current absent payload_ok (hole_first : bool) blocks (payload : list nat) :=
  if current && absent && payload_ok then
    let zeros := repeat 0 blocks in
    Some (if hole_first then zeros ++ payload else payload ++ zeros)
  else None.

Theorem absent_leaf_payload_reply_requires_checked_absence current absent payload_ok hole_first blocks payload reply :
  absent_leaf_payload_reply current absent payload_ok hole_first blocks payload = Some reply ->
  current = true /\ absent = true /\ payload_ok = true /\
  reply = (if hole_first then repeat 0 blocks ++ payload else payload ++ repeat 0 blocks).
Proof. destruct current, absent, payload_ok; simpl; intros H; inversion H; auto. Qed.

(* Exactly one intersecting span is checked. Only the complement of that
   span in the request may be returned as zero. *)
Definition mapped_padding_reply current one_span payload_ok before after (payload : list nat) :=
  if current && one_span && payload_ok then Some (repeat 0 before ++ payload ++ repeat 0 after)
  else None.

Theorem mapped_padding_reply_requires_a_checked_span current one_span payload_ok before after payload reply :
  mapped_padding_reply current one_span payload_ok before after payload = Some reply ->
  current = true /\ one_span = true /\ payload_ok = true /\
  reply = repeat 0 before ++ payload ++ repeat 0 after.
Proof. destruct current, one_span, payload_ok; simpl; intros H; inversion H; auto. Qed.
