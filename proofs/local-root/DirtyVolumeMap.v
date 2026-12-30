(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Lia.
Import ListNotations.
Section Pages.
Context {Page Ref : Type}.
Variables (old : Page -> option Ref) (occupied touched : Page -> bool) (staged : Page -> Ref).
(* The decoded tree has precisely the occupied pages. At fixed height, an
   edit cannot change membership of a page disjoint from the dirty range. *)
Hypothesis untouched_membership : forall p, touched p = false ->
  occupied p = match old p with Some _ => true | None => false end.
Definition rebuild p := if occupied p then
  if touched p then Some (staged p) else old p else None.
Definition patch p := if touched p then
  if occupied p then Some (staged p) else None else old p.
Theorem dirty_path_equivalence p : patch p = rebuild p.
Proof. unfold patch,rebuild. destruct (touched p) eqn:E; [now destruct (occupied p)|].
 rewrite (untouched_membership _ E); now destruct (old p). Qed.
Definition writes p := touched p && occupied p.
Definition action p := if touched p then Some (if occupied p then Some (staged p) else None) else None.
Definition cost p := match action p with Some (Some _) => 1 | _ => 0 end.
Theorem exact_reservation pages : fold_right (fun p n => cost p+n) 1 pages = S (length (filter writes pages)).
Proof. induction pages as [|p ps IH]; [reflexivity|]. simpl. rewrite IH.
 unfold cost,action,writes. destruct (touched p), (occupied p); simpl; lia. Qed.
End Pages.
Section Reachability.
Variables (before after inside belongs : nat -> bool).
Hypothesis unchanged : forall q, inside q = false -> before q = after q.
Theorem disjoint_occupancy : (forall q, belongs q = true -> inside q = false) ->
 ((exists q, belongs q = true /\ before q = true) <-> (exists q, belongs q = true /\ after q = true)).
Proof. intro H; split; intros [q [B E]]; exists q; split; auto;
 specialize (unchanged q (H q B)); congruence. Qed.
End Reachability.

(* A detached leaf contains no selected Pool root. Preparation borrows the
   one export's dirty image exclusively; selection still checks its current
   predecessor and capacity against the live Pool. *)
Section PreparedLeaf.
Context {Image Leaf : Type}.
Variable pack : Image -> Leaf.

Definition select_leaf (same_predecessor has_credit : bool) (leaf : Leaf) :=
  if same_predecessor && has_credit then Some leaf else None.

Theorem detached_leaf_selects_the_same_patch image current credit :
  let ready := pack image in
  select_leaf current credit ready = select_leaf current credit (pack image).
Proof. reflexivity. Qed.

Theorem prepared_leaf_refused_without_authority image current credit :
  current = false \/ credit = false -> select_leaf current credit (pack image) = None.
Proof. unfold select_leaf. intros [-> | ->]; [reflexivity | now destruct current]. Qed.

(* Moving a bounded list of leaves before owner entry preserves the ordered
   patches. Wider batches have a separate budget for copied span metadata. *)
Definition batch_cost (cost : Image -> nat) (images : list Image) :=
  fold_right (fun image total => cost image + total) 0 images.

Definition pack_bounded (edits spans payloads : Image -> nat)
    budget (images : list Image) :=
  if ((1 <=? length images) && (length images <=? 8)) &&
     (((batch_cost edits images <=? budget) &&
       ((length images <=? 5) || (batch_cost spans images <=? 64))) ||
      (((batch_cost edits images <=? 64) && (batch_cost spans images <=? 64)) &&
       (batch_cost payloads images <=? budget)))
  then Some (map pack images) else None.

Theorem bounded_preparation_keeps_order_and_budget edits spans payloads budget images leaves :
  pack_bounded edits spans payloads budget images = Some leaves ->
  leaves = map pack images /\ 1 <= length images <= 8 /\
  ((batch_cost edits images <= budget /\
    (length images <= 5 \/ batch_cost spans images <= 64)) \/
   (batch_cost edits images <= 64 /\ batch_cost spans images <= 64 /\
    batch_cost payloads images <= budget)).
Proof.
  unfold pack_bounded. destruct (_ && _) eqn:Bound; [|discriminate].
  intro H. inversion H. apply andb_true_iff in Bound as [Bounds Costs].
  apply andb_true_iff in Bounds as [Nonempty Count].
  repeat split; try now apply Nat.leb_le.
  apply orb_true_iff in Costs as [Ordinary|Discard].
  - left. apply andb_true_iff in Ordinary as [Edits Spans].
    split; [now apply Nat.leb_le|].
    apply orb_true_iff in Spans as [Small|Sparse].
    + left. now apply Nat.leb_le.
    + right. now apply Nat.leb_le.
  - right. apply andb_true_iff in Discard as [Both Payloads].
    apply andb_true_iff in Both as [Edits Spans].
    repeat split; now apply Nat.leb_le.
Qed.
End PreparedLeaf.

(* A guarded idle publication packs the whole dirty graph, not just one
   off-owner preparation. Each leaf rounds its own nonzero blocks up to
   16-block objects. The mirror append quote must cover those blocks;
   the real publisher still checks the encoded sizes and available space. *)
Module GuardedWriteback.
Definition total (xs : list nat) := fold_right Nat.add 0 xs.
Definition objects blocks := total (map (fun n => (n + 15) / 16) blocks).

Lemma leaf_rounding blocks :
  16 * objects blocks <= total blocks + 15 * length blocks.
Proof.
  unfold objects, total. induction blocks as [|n rest IH]; [cbn; lia|].
  cbn [map fold_right length].
  pose proof (Nat.Div0.mul_div_le (n + 15) 16). lia.
Qed.

(* At most one new leaf per touched slot, one map node per distinct
   descendant, the map root and the semantic volume root. The selecting
   Pool root is not part of this dependency count. Units are 4 KiB. *)
Theorem guarded_graph_fits_object_limit blocks descendants claim :
  length blocks <= 8 -> descendants <= 8 ->
  total blocks <= claim -> claim <= 64 ->
  objects blocks + length blocks + descendants + 2 <= 29.
Proof. pose proof (leaf_rounding blocks). lia. Qed.
(* Dirty edits include holes. Charge one payload slot per 16 edits,
   rounded up separately at each leaf, without walking individual edits.
   The guarded publisher can stage at most 32 dependencies; reserve the
   full descendant allowance even if this map needs fewer nodes. *)
Lemma holes_only_lower_cost payloads edits :
  Forall2 le payloads edits ->
  total payloads <= total edits /\ objects payloads <= objects edits /\
  length payloads = length edits.
Proof.
  unfold objects, total. induction 1; cbn [map fold_right length]; [lia|].
  pose proof (Nat.Div0.div_le_mono (x + 15) (y + 15) 16 ltac:(lia)). lia.
Qed.

Theorem one_chunk_fits_guarded_plan payloads edits descendants :
  Forall2 le payloads edits -> total edits <= 256 ->
  objects edits + length edits + 10 <= 32 -> descendants <= 8 ->
  total payloads <= 256 /\
  objects payloads + length payloads + descendants + 2 <= 32.
Proof. intro H. pose proof (holes_only_lower_cost _ _ H). lia. Qed.

(* A whole file grant and every other pending writer stay protected on
   each member. Passing the work bound alone cannot authorize an append. *)
Definition fits_member free dependencies selector pending this files :=
  (this <=? pending) &&
  (dependencies + selector + (pending - this) + files <=? free).
Theorem coupled_preserves_peers free dependencies selector pending this files :
  fits_member free dependencies selector pending this files = true ->
  this <= pending /\ dependencies + selector <= free /\
  pending - this + files <= free - (dependencies + selector).
Proof. unfold fits_member. rewrite andb_true_iff, !Nat.leb_le. lia. Qed.

(* Project known dirty leaves with their actual post-edit counts and
   charge every touched block of a fresh leaf. Zero entries can vanish;
   counting them once is conservative. No permission to spend follows. *)
Definition bounded counts :=
  length counts <= 8 /\ total counts <= 256 /\
  objects counts + length counts + 10 <= 32.

Theorem projected_guard_covers_fresh_holes actual quoted :
  Forall2 le actual quoted -> bounded quoted -> bounded actual.
Proof.
  intro H. pose proof (holes_only_lower_cost _ _ H). unfold bounded. lia.
Qed.

(* Work is split between requests, never within one. A retired prefix
   leaves only the new request. An isolated request spans at most two
   leaves. Map depth and member funding are separate checks. *)
Theorem fresh_request_fits edits :
  length edits <= 2 -> total edits <= 256 -> bounded edits.
Proof. unfold bounded. pose proof (leaf_rounding edits). lia. Qed.

(* After selecting an older write, the private overlay is empty. A zero
   on newly selected data now needs a tombstone, even if the request
   could previously have cancelled the private edit. *)
Definition visible (base : bool) (pending : option bool) :=
  match pending with None => base | Some mapped => mapped end.
Definition change base next := if base || next then Some next else None.
Theorem replan_after_prefix base pending next :
  let selected := visible base pending in
  visible selected (change selected next) = visible base (change base next).
Proof. destruct base, pending as [[]|], next; reflexivity. Qed.
Example stale_cancel_would_resurrect :
  visible true (change false false) <> visible true (change true false).
Proof. discriminate. Qed.

(* A reservation can arrive or disappear between any two requests. No
   file transition may assume it can force a client to issue a FLUSH. *)
Inductive mounted : list nat -> bool -> Prop :=
| Clean grant : mounted [] grant
| FileTurn dirty old new : mounted dirty old -> mounted dirty new
| Buffered dirty grant quoted actual :
    mounted dirty grant -> bounded quoted -> Forall2 le actual quoted ->
    mounted actual grant
| AfterDrain dirty grant fresh :
    mounted dirty grant -> length fresh <= 2 -> total fresh <= 256 ->
    mounted fresh grant.

Theorem drain_independent_of_grant dirty grant :
  mounted dirty grant -> bounded dirty.
Proof.
  intro H. induction H.
  - unfold bounded, objects, total. simpl. lia.
  - assumption.
  - eapply projected_guard_covers_fresh_holes; eassumption.
  - apply fresh_request_fits; assumption.
Qed.

(* Admitting a fifth adjacent request just because the grant is absent
   leaves no bounded turn for a grant issued immediately afterwards. *)
Example cannot_defer_to_first_grant : ~ mounted [256; 64] false.
Proof.
  intro H. apply drain_independent_of_grant in H.
  destruct H as [_ [H _]]. cbn in H. lia.
Qed.
End GuardedWriteback.
Print Assumptions GuardedWriteback.drain_independent_of_grant.
Print Assumptions GuardedWriteback.cannot_defer_to_first_grant.
Print Assumptions GuardedWriteback.projected_guard_covers_fresh_holes.
Print Assumptions GuardedWriteback.fresh_request_fits.
Print Assumptions GuardedWriteback.replan_after_prefix.
Print Assumptions GuardedWriteback.one_chunk_fits_guarded_plan.
Print Assumptions GuardedWriteback.coupled_preserves_peers.

Print Assumptions GuardedWriteback.guarded_graph_fits_object_limit.

(* Two mounted volumes can own ready work without either reserving a turn
   in the selecting publisher. Installation updates just the selected
   dataset in the current root, not in the preparer's earlier Pool view. *)
Definition install (root : nat -> nat) (dataset revision : nat) :=
  fun other => if Nat.eqb dataset other then revision else root other.

Theorem later_ready_volume_keeps_sibling_publication root earlier later a b :
  earlier <> later ->
  install (install root later b) earlier a later = b /\
  install (install root later b) earlier a earlier = a.
Proof.
  intro H. apply Nat.eqb_neq in H. unfold install.
  now rewrite H, !Nat.eqb_refl.
Qed.

Definition reserve_preparation (held : nat) :=
  if held <? 2 then Some (S held) else None.

Theorem third_preparation_does_not_acquire_credit :
  reserve_preparation 1 = Some 2 /\ reserve_preparation 2 = None.
Proof. now split. Qed.

(* Waiters enter the Pool publisher only after obtaining a credit and
   completing preparation. Ticket order applies to admission, not sealing. *)
Definition admit_preparation (head ticket held : nat) :=
  if Nat.eqb head ticket then reserve_preparation held else None.

Theorem saturated_head_waits_outside_publisher head :
  admit_preparation head head 2 = None /\
  admit_preparation head head 1 = Some 2.
Proof. unfold admit_preparation. now rewrite Nat.eqb_refl. Qed.

Theorem later_waiter_cannot_take_released_credit head later :
  head <> later -> admit_preparation head later 1 = None.
Proof. intro H. apply Nat.eqb_neq in H. unfold admit_preparation. now rewrite H. Qed.

(* Admission has already reserved the complete successor's cost. One
   exclusive export applies the change and acknowledges only after copying. *)
Definition stage_volume_write (admitted copied : bool) (old next : nat) :=
  if admitted && copied then (next, true) else (old, false).

Theorem volume_write_requires_admission_and_copy old next :
  stage_volume_write false true old next = (old, false) /\
  stage_volume_write true false old next = (old, false) /\
  stage_volume_write true true old next = (next, true).
Proof. repeat split. Qed.

(* Classification depends only on the borrowed request, never on a previous
   mapping. The live base still decides whether a zero needs a tombstone. *)
Definition classify_volume_block (bytes : list nat) :=
  existsb (fun byte => negb (byte =? 0)) bytes.

Definition stage_classified_block (nonzero base : bool) := nonzero || base.

Theorem classified_volume_block_uses_live_base bytes base :
  stage_classified_block (classify_volume_block bytes) base =
    (if classify_volume_block bytes then true else base).
Proof. unfold stage_classified_block. now destruct (classify_volume_block bytes). Qed.

(* Both an overwrite and a tombstone count as edits. Only the requested
   blocks must be unedited; the borrowed export keeps the edits fixed. *)
Theorem unedited_volume_read_matches_overlay {Block : Type}
    (base : nat -> Block) (edit : nat -> option Block) blocks :
  forallb (fun block => match edit block with None => true | Some _ => false end) blocks = true ->
  map (fun block => match edit block with None => base block | Some data => data end) blocks =
    map base blocks.
Proof.
  induction blocks as [|block rest IH]; [reflexivity|].
  simpl. destruct (edit block); [discriminate|].
  intro H. now rewrite (IH H).
Qed.

(* Planning from an already authenticated private map has no effect on
   either the staged bytes or the grant. The exclusive export fixes that
   map through live fence and capacity admission. *)
Section PreparedWrite.
Context {Image Request Plan : Type}.
Variable plan : Image -> Request -> Plan.
Variable apply_plan : Image -> Plan -> Image.
Variable quote : Plan -> nat.
Variable reserve : nat -> nat -> option nat.

Definition admit_private_write (live : bool) image prior p :=
  if live then
    match reserve prior (quote p) with
    | Some next => (apply_plan image p, next, true)
    | None => (image, prior, false)
    end
  else (image, prior, false).

Theorem planning_before_owner_preserves_admission live image prior request :
  let prepared := plan image request in
  admit_private_write live image prior prepared =
  admit_private_write live image prior (plan image request).
Proof. reflexivity. Qed.

Theorem private_write_refusal_preserves_image_and_grant live image prior p :
  live = false \/ reserve prior (quote p) = None ->
  admit_private_write live image prior p = (image, prior, false).
Proof. unfold admit_private_write. intros [-> | H]; [reflexivity | now destruct live; rewrite ?H]. Qed.

(* An absent map proves a fresh leaf has neither committed spans nor
   staged edits. A present map alone cannot prove that. *)
Definition fresh_leaf_plan (vacant : Image) (committed_map : option Image) request :=
  match committed_map with
  | None => Some (plan vacant request)
  | Some _ => None
  end.

Theorem empty_map_plan_matches_guarded lookup vacant root request ready live prior :
  lookup None = vacant ->
  fresh_leaf_plan vacant root request = Some ready ->
  root = None /\
  admit_private_write live vacant prior ready =
  admit_private_write live vacant prior (plan (lookup root) request).
Proof.
  intros H. destruct root; simpl; [discriminate |].
  intros Eq. injection Eq as <-. now rewrite H.
Qed.

(* A single-leaf capture gives the planner its exact guarded source. The
   source can describe a hole but must still belong to the live predecessor. *)
Definition admit_captured_write (live same_source : bool) image prior p :=
  admit_private_write (live && same_source) image prior p.

Theorem captured_leaf_plan_matches_guarded live image prior source request :
  source = image ->
  admit_captured_write live true image prior (plan source request) =
  admit_private_write live image prior (plan image request).
Proof. intros ->. unfold admit_captured_write. now rewrite andb_true_r. Qed.

Theorem captured_leaf_refusal_preserves_image_and_grant live same_source image prior p :
  same_source = false \/ live = false \/ reserve prior (quote p) = None ->
  admit_captured_write live same_source image prior p = (image, prior, false).
Proof.
  unfold admit_captured_write. intros [-> | [-> | H]];
    apply private_write_refusal_preserves_image_and_grant;
    [left; now rewrite andb_false_r | now left | now right].
Qed.

(* Both planners consume the same owned, authenticated bytes. A failed
   decode cannot enter live admission. *)
Context {Bytes : Type}.
Variable decode : Bytes -> option Image.

Definition admit_decoded_leaf live current image prior bytes request :=
  match decode bytes with
  | Some source => admit_captured_write live current image prior (plan source request)
  | None => (image, prior, false)
  end.

Theorem detached_leaf_decode_matches_guarded live image prior guarded captured request :
  captured = guarded ->
  admit_decoded_leaf live true image prior captured request =
  match decode guarded with
  | Some source => admit_private_write live image prior (plan source request)
  | None => (image, prior, false)
  end.
Proof. intros ->. unfold admit_decoded_leaf, admit_captured_write. now rewrite andb_true_r. Qed.

Theorem detached_leaf_decode_refusal_is_nonmutating live current image prior bytes request :
  decode bytes = None ->
  admit_decoded_leaf live current image prior bytes request = (image, prior, false).
Proof. intro H. unfold admit_decoded_leaf. now rewrite H. Qed.
End PreparedWrite.

(* The export fixes both private leaves. Admission quotes the combined
   successor before either new leaf becomes visible. *)
Definition admit_private_pair (live : bool) (reserve : nat -> bool)
    (left_bound right_bound : nat) (old next : nat * nat) :=
  if live && reserve (left_bound + right_bound) then (next, true) else (old, false).

Theorem private_pair_requires_combined_credit live reserve left right old next :
  (reserve (left + right) = false ->
    admit_private_pair live reserve left right old next = (old, false)) /\
  (admit_private_pair live reserve left right old next = (next, true) ->
    live = true /\ reserve (left + right) = true).
Proof.
  unfold admit_private_pair. destruct live, (reserve (left + right)); cbn;
    split; intros H; try discriminate; auto.
Qed.

(* A previously private plan or an authenticated fresh leaf both supply an
   exact source. Neither half can spend the grant or install on its own. *)
Definition admit_captured_pair live current reserve left right old next :=
  admit_private_pair (live && current) reserve left right old next.

Theorem captured_pair_matches_guarded live reserve left right old next :
  admit_captured_pair live true reserve left right old next =
  admit_private_pair live reserve left right old next.
Proof. unfold admit_captured_pair. now rewrite andb_true_r. Qed.

Theorem captured_pair_refusal_keeps_both_leaves live current reserve left right old next :
  current = false \/ live = false \/ reserve (left + right) = false ->
  admit_captured_pair live current reserve left right old next = (old, false).
Proof.
  unfold admit_captured_pair, admit_private_pair.
  intros [-> | [-> | ->]]; now rewrite ?andb_false_r.
Qed.

(* Only a clean refusal may return a private leader pack. Its map
   observation is checked again and the serial publication prices its own
   successor; a pair's quote never grants serial authority. *)
Inductive pair_finish := PairSelected | PairDeclined | PairUncertain.

Definition reuse_refused_leader finish verified current funded :=
  match finish with
  | PairDeclined => verified && current && funded
  | _ => false
  end.

Theorem reuse_requires_clean_refusal_and_live_serial_credit finish verified current funded :
  reuse_refused_leader finish verified current funded = true ->
  finish = PairDeclined /\ verified = true /\ current = true /\ funded = true.
Proof. destruct finish; simpl; try discriminate. rewrite !andb_true_iff. intuition. Qed.

(* The returned follower carries private bytes, not a live reservation.
   A change while the queue waits invalidates reuse even if the pair saw
   the predecessor as current. *)
Definition reuse_returned_follower finish verified at_decline at_serial funded :=
  at_decline && reuse_refused_leader finish verified at_serial funded.

Theorem follower_handoff_rechecks_live_serial_authority finish verified at_decline at_serial funded :
  reuse_returned_follower finish verified at_decline at_serial funded = true ->
  finish = PairDeclined /\ verified = true /\ at_decline = true /\ at_serial = true /\ funded = true.
Proof.
  unfold reuse_returned_follower. rewrite andb_true_iff. intros [Hold H].
  apply reuse_requires_clean_refusal_and_live_serial_credit in H. intuition.
Qed.

(* A zero/discard keeps a tombstone only when committed data exists at that
   block. Cancelling an edit over a hole removes it instead. *)
Definition planned_zero (in_base : bool) : option (option nat) :=
  if stage_classified_block false in_base then Some None else None.

Theorem planned_zero_preserves_sparse_meaning in_base prior :
  (planned_zero in_base = Some None <-> in_base = true) /\
  (match planned_zero in_base with
   | Some None => 0
   | Some (Some bytes) => bytes
   | None => if in_base then prior else 0
   end) = 0.
Proof. destruct in_base; cbn; intuition congruence. Qed.

(* The same live pair admission handles captured zero edits, including a
   hole in either leaf. The capture must match the committed occupancy. *)
Theorem captured_zero_pair_matches_guarded
    live reserve left right old base_left base_right captured_left captured_right :
  captured_left = base_left -> captured_right = base_right ->
  admit_captured_pair live true reserve left right old
    (match planned_zero captured_left with Some _ => 1 | None => 0 end,
     match planned_zero captured_right with Some _ => 1 | None => 0 end) =
  admit_private_pair live reserve left right old
    (match planned_zero base_left with Some _ => 1 | None => 0 end,
     match planned_zero base_right with Some _ => 1 | None => 0 end).
Proof. intros -> ->. apply captured_pair_matches_guarded. Qed.

(* A planned dirty fragment grants no authority over the other leaf.
   Authentication of that leaf and combined admission precede both edits. *)
Definition admit_private_and_fresh live (fresh : option nat) reserve left old next :=
  match fresh with
  | Some fresh_bound => admit_private_pair live reserve left fresh_bound old next
  | None => (old, false)
  end.

Theorem mixed_leaf_write_requires_authentication_and_combined_credit
    live fresh reserve left old next :
  (fresh = None -> admit_private_and_fresh live fresh reserve left old next = (old, false)) /\
  (admit_private_and_fresh live fresh reserve left old next = (next, true) ->
   exists fresh_bound, fresh = Some fresh_bound /\ live = true /\ reserve (left + fresh_bound) = true).
Proof.
  split; [now intros -> |].
  destruct fresh as [fresh_bound|]; [|discriminate].
  cbn. intros H. exists fresh_bound. split; [reflexivity|].
  now apply (proj2 (private_pair_requires_combined_credit live reserve left fresh_bound old next)).
Qed.

Section PinnedFlushMap.
Context {Owner Root Birth Node Publication : Type}.
Variables (owner_eq : Owner -> Owner -> bool)
          (root_eq : Root -> Root -> bool)
          (birth_eq : Birth -> Birth -> bool).
Hypotheses (owner_eq_sound : forall x y, owner_eq x y = true -> x = y)
           (root_eq_sound : forall x y, root_eq x y = true -> x = y)
           (birth_eq_sound : forall x y, birth_eq x y = true -> x = y).
Variable checked_node : Owner -> Root -> Birth -> option Node.
Variable publish : Node -> Publication.

(* The raw pin protects the reads, not later admission. The checked bytes
   must decode the node from that exact birth; a failed check yields None.
   Guarded capture/publication runs with the current owner and root. *)
Definition pinned_flush_map old_owner old_root old_birth live_owner live_root live_birth
    (read : option Node) : option Publication :=
  let guarded := fun _ : unit => option_map publish (checked_node live_owner live_root live_birth) in
  if owner_eq old_owner live_owner && root_eq old_root live_root && birth_eq old_birth live_birth
  then match read with Some node => Some (publish node) | None => guarded tt end
  else guarded tt.

Theorem pinned_flush_map_matches_guarded
    old_owner old_root old_birth live_owner live_root live_birth read :
  (forall n, read = Some n -> checked_node old_owner old_root old_birth = Some n) ->
  pinned_flush_map old_owner old_root old_birth live_owner live_root live_birth read =
  option_map publish (checked_node live_owner live_root live_birth).
Proof.
  intros verified. unfold pinned_flush_map.
  destruct (_ && _) eqn:equal; [|reflexivity].
  apply andb_true_iff in equal as [pair birth].
  apply andb_true_iff in pair as [owner root].
  apply owner_eq_sound in owner. apply root_eq_sound in root. apply birth_eq_sound in birth.
  subst. destruct read as [n|]; [now rewrite (verified n eq_refl)|reflexivity].
Qed.

Theorem pinned_flush_map_failed_read_never_supplies_a_node
    old_owner old_root old_birth live_owner live_root live_birth :
  pinned_flush_map old_owner old_root old_birth live_owner live_root live_birth None =
  option_map publish (checked_node live_owner live_root live_birth).
Proof. unfold pinned_flush_map. now destruct (_ && _). Qed.
End PinnedFlushMap.

(* A present child must have the observed birth. An absent edge requires no
   child I/O, but still depends on the checked parent. Neither case can
   spend capacity or publish before the live selection. *)
Definition flush_branch_current parent (child : option bool) :=
  parent && match child with Some current => current | None => true end.

Theorem flush_branch_refuses_either_stale_node :
  flush_branch_current false (Some true) = false /\
  flush_branch_current true (Some false) = false /\
  flush_branch_current false None = false.
Proof. repeat split. Qed.

Theorem flush_branch_matches_guarded
    {Node Reply : Type} (publish : Node -> nat -> Reply) capacity
    parent child loaded fresh :
  (flush_branch_current parent child = true -> loaded = fresh) ->
  publish (if flush_branch_current parent child then loaded else fresh) capacity =
  publish fresh capacity.
Proof. destruct (flush_branch_current parent child); [intros Same; now rewrite (Same eq_refl)|easy]. Qed.

Definition flush_branches_current parent left right :=
  flush_branch_current (flush_branch_current parent left) right.

(* A detached edit only supplies the fresh leaf. Guarded admission still
   prices the old private image and checks the combined reservation. *)
Definition fresh_edit_leaf owner root parent child (verified guarded : option nat) :=
  if owner && root && flush_branch_current parent child then
    match verified with Some leaf => Some leaf | None => guarded end
  else guarded.

Theorem stale_leaf_uses_guarded_edit owner root parent verified guarded reserve left old next :
  admit_private_and_fresh (owner && root)
    (fresh_edit_leaf owner root parent (Some false) verified guarded) reserve left old next =
  admit_private_and_fresh (owner && root) guarded reserve left old next.
Proof. now destruct owner, root, parent. Qed.

Theorem flush_branches_require_every_observation parent left right :
  flush_branches_current parent left right = true ->
  parent = true /\ left <> Some false /\ right <> Some false.
Proof. destruct parent, left as [[]|], right as [[]|]; cbn; intuition discriminate. Qed.

(* Standalone retirement closes admission to new media stages. The edit
   drops its prefix pin before it waits to reacquire the open owner. The
   sibling may advance the Pool while the pin is held, but the edit must
   observe its own root and the selected births under the reopened owner. *)
Definition standalone_fresh_edit open_ pinned owner root parent child
    (verified guarded : option nat) reserve left old next :=
  if open_ && negb pinned then
    admit_private_and_fresh (owner && root)
      (fresh_edit_leaf owner root parent child verified guarded) reserve left old next
  else (old, false).

Theorem standalone_edit_cannot_reserve_in_closed_turn pinned owner root parent child
    verified guarded reserve left old next :
  standalone_fresh_edit false pinned owner root parent child verified guarded reserve left old next = (old, false).
Proof. reflexivity. Qed.

Theorem standalone_edit_waits_without_pin open_ owner root parent child
    verified guarded reserve left old next :
  standalone_fresh_edit open_ true owner root parent child verified guarded reserve left old next = (old, false).
Proof. now destruct open_. Qed.

Theorem standalone_edit_after_relocation_reprices_guarded owner root parent
    verified guarded reserve left old next :
  standalone_fresh_edit true false owner root parent (Some false) verified guarded reserve left old next =
  admit_private_and_fresh (owner && root) guarded reserve left old next.
Proof. apply stale_leaf_uses_guarded_edit. Qed.

Print Assumptions standalone_edit_cannot_reserve_in_closed_turn.
Print Assumptions standalone_edit_waits_without_pin.
Print Assumptions standalone_edit_after_relocation_reprices_guarded.
(* Select the two verified leaves together or use the guarded pair. *)
Definition fresh_edit_pair parent left right (verified guarded : option (nat * nat)) :=
  if flush_branches_current parent left right then
    match verified with Some leaves => Some leaves | None => guarded end
  else guarded.

Theorem stale_second_leaf_discards_the_whole_pair parent left verified guarded :
  fresh_edit_pair parent left (Some false) verified guarded = guarded.
Proof. now destruct parent, left as [[]|]. Qed.

(* A missing branch certifies a hole. A present branch must still match
   even when its selected leaf is absent. *)
Definition fresh_edit_path parent branch child verified guarded :=
  fresh_edit_leaf true true (flush_branch_current parent branch) child verified guarded.

Theorem stale_branch_reprices_edit parent child verified guarded reserve left old next :
  admit_private_and_fresh true
    (fresh_edit_path parent (Some false) child verified guarded) reserve left old next =
  admit_private_and_fresh true guarded reserve left old next.
Proof. now destruct parent, child as [[]|]. Qed.

Theorem shared_branch_pair_requires_every_birth parent branch left right verified guarded :
  parent = false \/ branch = Some false \/ left = Some false \/ right = Some false ->
  fresh_edit_pair (flush_branch_current parent branch) left right verified guarded = guarded.
Proof. destruct parent, branch as [[]|], left as [[]|], right as [[]|]; cbn; intuition discriminate. Qed.

(* Each present branch must still match, even if its leaf was absent. *)
Theorem split_branch_pair_requires_both_branches root branch_a branch_b left right verified guarded :
  branch_a = Some false \/ branch_b = Some false ->
  fresh_edit_pair (flush_branches_current root branch_a branch_b) left right verified guarded = guarded.
Proof. destruct root, branch_a as [[]|], branch_b as [[]|]; cbn; intuition discriminate. Qed.

(* Two paths at three levels share the root and can contribute at most
   two interior nodes at each lower map level and two span leaves. *)
Definition three_level_edit_current root upper_a upper_b lower_a lower_b :=
  flush_branches_current (flush_branches_current root upper_a upper_b) lower_a lower_b.

Theorem three_level_edit_refuses_stale_interior root a b c d left right verified guarded :
  a = Some false \/ b = Some false \/ c = Some false \/ d = Some false ->
  fresh_edit_pair (three_level_edit_current root a b c d) left right verified guarded = guarded.
Proof. destruct root, a as [[]|], b as [[]|], c as [[]|], d as [[]|]; cbn; intuition discriminate. Qed.

Theorem three_level_edit_node_budget upper lower leaves :
  upper <= 2 -> lower <= 2 -> leaves <= 2 -> 1 + upper + lower + leaves <= 7.
Proof. lia. Qed.

(* Each paired FLUSH can use its existing one-pin walk for at most two
   paths. The two walks do not share observations or spend span-leaf reads. *)
Theorem three_level_flush_pair_node_budget left_upper left_lower right_upper right_lower :
  left_upper <= 2 -> left_lower <= 2 -> right_upper <= 2 -> right_lower <= 2 ->
  1 + left_upper + left_lower <= 5 /\ 1 + right_upper + right_lower <= 5.
Proof. lia. Qed.

Theorem four_level_edit_node_budget top middle bottom leaves :
  top <= 2 -> middle <= 2 -> bottom <= 2 -> leaves <= 2 ->
  1 + top + middle + bottom + leaves <= 9.
Proof. lia. Qed.

Theorem four_level_edit_refuses_stale_extra_interior root a b c d e f left right verified guarded :
  e = Some false \/ f = Some false ->
  fresh_edit_pair (flush_branches_current (three_level_edit_current root a b c d) e f)
    left right verified guarded = guarded.
Proof.
  generalize (three_level_edit_current root a b c d).
  intros current stale.
  now apply split_branch_pair_requires_both_branches.
Qed.

(* In a five-level map the two paths need eight interior nodes before
   counting shared prefixes. The six-slot budget requires two shared nodes. *)
Theorem five_level_edit_pair_prefix_budget shared :
  shared <= 4 -> (1 + (8 - shared) + 2 <= 9 <-> 2 <= shared).
Proof. lia. Qed.

Theorem six_level_edit_pair_prefix_budget shared :
  shared <= 5 -> (1 + (10 - shared) + 2 <= 9 <-> 4 <= shared).
Proof. lia. Qed.

(* The same open-turn test applies after a two-level read. A changed
   intermediate branch cannot supply a leaf or certify an absent edge. *)
Theorem standalone_two_level_edit_after_branch_relocation open_ pinned owner root parent child
    verified guarded reserve left old next :
  standalone_fresh_edit open_ pinned owner root (flush_branch_current parent (Some false)) child
    verified guarded reserve left old next =
  if open_ && negb pinned then admit_private_and_fresh (owner && root) guarded reserve left old next
  else (old, false).
Proof. now destruct open_, pinned, owner, root, parent. Qed.

(* One leaf never needs more than five interiors at any supported depth. *)
Theorem standalone_single_path_budget depth : depth <= 5 -> 1 + depth + 1 <= 7.
Proof. lia. Qed.

Theorem standalone_single_path_changed_interior open_ pinned owner root (observed : list bool)
    child verified guarded reserve left old next :
  In false observed ->
  standalone_fresh_edit open_ pinned owner root (forallb (fun current => current) observed)
    child verified guarded reserve left old next =
  if open_ && negb pinned then admit_private_and_fresh (owner && root) guarded reserve left old next
  else (old, false).
Proof.
  intros stale.
  assert (forallb (fun current => current) observed = false) as not_current.
  { destruct (forallb _ _) eqn:current; [|reflexivity].
    apply forallb_forall with (x := false) in current; [discriminate|assumption]. }
  rewrite not_current. now destruct open_, pinned, owner, root.
Qed.

Definition standalone_pair_admission open_ pinned owner root parent a b verified guarded reserve old next :=
  if open_ && negb pinned then
    match fresh_edit_pair parent a b verified guarded with
    | Some (left_bound, right_bound) =>
        admit_private_pair (owner && root) reserve left_bound right_bound old next
    | None => (old, false)
    end
  else (old, false).

Theorem standalone_pair_waits_without_pin open_ owner root parent a b verified guarded reserve old next :
  standalone_pair_admission open_ true owner root parent a b verified guarded reserve old next = (old, false).
Proof. now destruct open_. Qed.

Theorem standalone_pair_stale_second_reprices_both owner root parent a verified guarded reserve old next :
  standalone_pair_admission true false owner root parent a (Some false) verified guarded reserve old next =
  match guarded with
  | Some (l, r) => admit_private_pair (owner && root) reserve l r old next
  | None => (old, false)
  end.
Proof. now destruct parent, a as [[]|]. Qed.

Theorem three_level_flush_map_budget upper lower :
  upper <= 2 -> lower <= 2 -> 1 + upper + lower <= 5.
Proof. lia. Qed.

Theorem three_level_flush_uses_guarded_after_bottom_relocation
    {Node : Type} root a b c (detached guarded : Node) :
  (if three_level_edit_current root a b c (Some false) then detached else guarded) = guarded.
Proof. now destruct root, a as [[]|], b as [[]|], c as [[]|]. Qed.

(* Detached two-path verification can use the full supported depth.
   Guarded capture retains its smaller budget even after a read refusal. *)
Definition mounted_guarded_flush_descendants := 8.
Definition mounted_pinned_flush_descendants := 10.

Theorem mounted_flush_two_paths_fit depth shared :
  depth <= 5 -> 2 * depth - shared <= mounted_pinned_flush_descendants.
Proof. unfold mounted_pinned_flush_descendants. lia. Qed.

(* With three bottom paths, count the depths added by the second and
   third paths after their last shared ancestor. Keep the existing
   capture budget; only the two-path verifier gets the larger bound. *)
Definition mounted_pin_budget paths :=
  if paths <=? 2 then mounted_pinned_flush_descendants else mounted_guarded_flush_descendants.

Theorem mounted_deep_three_path_pin_limit second third :
  (5 + second + third <= mounted_pin_budget 3 <-> second + third <= 3).
Proof. change (5 + second + third <= 8 <-> second + third <= 3). lia. Qed.

Theorem mounted_wide_pin_preserves_capture_budget paths descendants :
  2 < paths -> descendants <= mounted_pin_budget paths ->
  descendants <= mounted_guarded_flush_descendants.
Proof.
  intros H Hfit. unfold mounted_pin_budget in Hfit.
  apply Nat.leb_gt in H. now rewrite H in Hfit.
Qed.

Inductive mounted_flush_source := PinnedMap | GuardedCapture | PackedLeaves.

Definition mounted_flush_pick (pinned : bool) (descendants : nat) :=
  if pinned then PinnedMap else
  if descendants <=? mounted_guarded_flush_descendants then GuardedCapture else PackedLeaves.

Theorem mounted_wide_flush_refusal_keeps_guarded_capture_bound descendants :
  mounted_guarded_flush_descendants < descendants ->
  mounted_flush_pick false descendants = PackedLeaves.
Proof.
  intros H. unfold mounted_flush_pick.
  apply Nat.leb_gt in H. now rewrite H.
Qed.

(* The turn observes an event before checking the pin count. If the check
   still saw a pin, its release signals the closed turn. Decoding owned
   bytes need not finish for either observation to make the turn runnable. *)
Definition leaf_release_wakes (turn_closed saw_pin : bool) :=
  negb saw_pin || turn_closed.

Theorem closed_checkpoint_sees_release_before_leaf_decode saw_pin :
  leaf_release_wakes true saw_pin = true.
Proof. now destruct saw_pin. Qed.

(* Returning the owner after admission exposes the reservation to peers,
   but only the exclusive export can install or observe its private edit. *)
Definition release_admitted_edit (admitted : bool) (old next : nat) :=
  if admitted then (old, next, true) else (old, old, false).

Theorem standalone_retry_releases_only_after_reserving live reserve left right old next :
  release_admitted_edit (snd (admit_private_pair live reserve left right (old, old) (next, next))) old next =
  if live && reserve (left + right) then (old, next, true) else (old, old, false).
Proof. unfold admit_private_pair. now destruct (live && reserve (left + right)). Qed.

(* An empty-predecessor encoding has no member births to pin. It supplies
   bytes, not authority: the live owner must still allow publication. *)
Definition first_flush_with_plan {A : Type}
    (live capacity : bool) (guarded : A) (prepared : option A) :=
  if live && capacity then Some (match prepared with Some p => p | None => guarded end)
  else None.

Theorem standalone_first_flush_preparation_matches_guarded
    {A : Type} live capacity (guarded : A) prepared :
  (forall p, prepared = Some p -> p = guarded) ->
  first_flush_with_plan live capacity guarded prepared =
  first_flush_with_plan live capacity guarded None.
Proof.
  intros Same. unfold first_flush_with_plan.
  destruct prepared as [p|]; [now rewrite (Same p eq_refl)|reflexivity].
Qed.

(* Reacquisition checks both exact predecessors and the joint credit.
   A clean decline returns no pair, so the two serial requests remain live. *)
Definition select_first_flush_pair {A : Type}
    (left_live right_live joint_credit : bool) (left right : A) :=
  if left_live && right_live && joint_credit then Some (left, right) else None.

Theorem standalone_prepared_first_pair_matches_guarded {A : Type}
    left_live right_live joint_credit (prepared_left prepared_right left right : A) :
  prepared_left = left -> prepared_right = right ->
  select_first_flush_pair left_live right_live joint_credit prepared_left prepared_right =
  select_first_flush_pair left_live right_live joint_credit left right.
Proof. now intros -> ->. Qed.

Theorem standalone_prepared_first_pair_has_no_partial_selection {A : Type}
    left_live right_live joint_credit (left right : A) :
  select_first_flush_pair left_live right_live joint_credit left right = Some (left, right) ->
  left_live = true /\ right_live = true /\ joint_credit = true.
Proof. now destruct left_live, right_live, joint_credit; simpl; try discriminate. Qed.

(* Private packing does not read the committed map. Finish on the live
   owner, so a failed predecessor read or a failed quote still declines. *)
Definition finish_packed_pair {Packed Successor : Type}
    (finish_left finish_right : Packed -> option Successor)
    credit left right :=
  match finish_left left, finish_right right with
  | Some l, Some r => select_first_flush_pair true true credit l r
  | _, _ => None
  end.

Theorem standalone_off_owner_pack_matches_guarded
    {Image Packed Successor : Type} (pack : Image -> Packed)
    (finish_left finish_right : Packed -> option Successor)
    credit left right packed_left packed_right :
  packed_left = pack left -> packed_right = pack right ->
  finish_packed_pair finish_left finish_right credit packed_left packed_right =
  finish_packed_pair finish_left finish_right credit (pack left) (pack right).
Proof. now intros -> ->. Qed.

Theorem standalone_packed_pair_refuses_unreadable_map
    {Packed Successor : Type} (finish_left finish_right : Packed -> option Successor)
    credit left right :
  finish_left left = None \/ finish_right right = None ->
  finish_packed_pair finish_left finish_right credit left right = None.
Proof. unfold finish_packed_pair. intros [-> | ->]; [reflexivity | now destruct (finish_left left)]. Qed.

(* Each observed birth is rechecked independently. An unreadable or stale
   capture supplies nothing in place of its live guarded predecessor. *)
Definition usable_pair_map {Node : Type} (current : bool)
    (observed guarded : option Node) :=
  if current then match observed with Some n => Some n | None => guarded end else guarded.

Theorem standalone_pair_maps_match_guarded
    {Node : Type} left_current right_current
    (left_read right_read guarded_left guarded_right : option Node) :
  (forall n, left_current = true -> left_read = Some n -> guarded_left = Some n) ->
  (forall n, right_current = true -> right_read = Some n -> guarded_right = Some n) ->
  (usable_pair_map left_current left_read guarded_left,
   usable_pair_map right_current right_read guarded_right) = (guarded_left, guarded_right).
Proof.
  intros Left Right. unfold usable_pair_map.
  destruct left_current, right_current, left_read, right_read;
    rewrite ?(Left _ eq_refl eq_refl), ?(Right _ eq_refl eq_refl); reflexivity.
Qed.

(* The export can reject an offer without consulting or changing the slot.
   Live authority and credit remain the owner's publication decision. *)
Definition offer_ready_flush {A : Type} (eligible : bool) (request : A)
    (waiting : list A) : list A :=
  if eligible then firstn 2 (waiting ++ [request]) else waiting.

Theorem serial_flush_keeps_ready_slot {A : Type} (serial left right : A) :
  offer_ready_flush true right
    (offer_ready_flush false serial (offer_ready_flush true left [])) = [left; right].
Proof. reflexivity. Qed.

(* The opening Pool shape can be a hint to start private work. Only the
   live owner can consume that result; otherwise redo the guarded path. *)
Definition serial_pack_after_wait {Image Packed Successor : Type}
    (pack : Image -> Packed) (finish : Packed -> Successor)
    (hint live : bool) (image : Image) : Successor :=
  let prepared := if hint then Some (pack image) else None in
  match live, prepared with
  | true, Some packed => finish packed
  | _, _ => finish (pack image)
  end.

Theorem serial_pack_hint_never_changes_selection {Image Packed Successor : Type}
    (pack : Image -> Packed) (finish : Packed -> Successor) hint live image :
  serial_pack_after_wait pack finish hint live image = finish (pack image).
Proof. now destruct hint, live. Qed.

(* An off-owner leaf pack has no predecessor observations. The serial
   permit can cover the same pack through a pinned map read. An absent,
   failed or stale read selects only via the guarded map. *)
Definition serial_map_after_pack {Map Pack Result : Type}
    (finish : Map -> Pack -> Result) (guarded : Pack -> Result)
    (rebuild : Result) (live : bool) (observed : option Map) (packed : Pack) : Result :=
  match live, observed with
  | true, Some map => finish map packed
  | false, Some _ => rebuild
  | _, None => guarded packed
  end.

Theorem serial_pack_pin_refusal_rereads_map
    {Map Pack Result : Type} (finish : Map -> Pack -> Result) guarded rebuild live packed :
  serial_map_after_pack finish guarded rebuild live None packed = guarded packed.
Proof. now destruct live. Qed.

Theorem serial_pack_stale_map_is_not_selected
    {Map Pack Result : Type} (finish : Map -> Pack -> Result) guarded rebuild observed packed :
  serial_map_after_pack finish guarded rebuild false (Some observed) packed = rebuild.
Proof. reflexivity. Qed.

(* A ready leader can privately pack the first unmapped image without
   waiting for the follower. Selection still consumes the live checks. *)
Theorem early_first_pair_leader_has_same_selection
    {Image Packed Successor : Type} (pack : Image -> Packed)
    (finish_left finish_right : Packed -> option Successor)
    credit left right :
  let prepared_leader := pack left in
  finish_packed_pair finish_left finish_right credit prepared_leader (pack right) =
  finish_packed_pair finish_left finish_right credit (pack left) (pack right).
Proof. reflexivity. Qed.

(* A joined pair keeps its slot until publication or decline. Taking
   custody of the follower closes offers, but does not reopen the slot. *)
Inductive ready_pair_phase := PairIdle | PairOpen | PairJoined | PairPublishing.

Definition pair_offer phase :=
  match phase with
  | PairIdle => (PairOpen, true)
  | PairOpen => (PairJoined, true)
  | _ => (phase, false)
  end.

Definition pair_take phase :=
  match phase with
  | PairJoined | PairOpen => PairPublishing
  | _ => phase
  end.

Theorem taking_pair_does_not_readmit :
  pair_offer (pair_take PairJoined) = (PairPublishing, false) /\
  pair_offer (pair_take PairOpen) = (PairPublishing, false).
Proof. now split. Qed.

(* The follower's exclusive export remains parked while it packs. If its
   leader arrives before handoff, the owner must be dropped before joining. *)
Definition pair_join_owner (owner follower_ready : bool) : bool :=
  owner && follower_ready.

Theorem joining_unfinished_follower_does_not_hold_owner owner :
  pair_join_owner owner false = false.
Proof. now destruct owner. Qed.

Theorem early_pair_follower_has_same_selection
    {Image Packed Successor : Type} (pack : Image -> Packed)
    (finish_left finish_right : Packed -> option Successor)
    credit left right :
  let prepared_follower := pack right in
  finish_packed_pair finish_left finish_right credit (pack left) prepared_follower =
  finish_packed_pair finish_left finish_right credit (pack left) (pack right).
Proof. reflexivity. Qed.

(* The ready slot funds a leaf pack even for a populated singleton.
   Packing grants no live authority and cannot replace its guarded map
   check when detached observations are missing or stale. *)
Definition pair_early_pack (raw_hint : bool) := raw_hint.

Theorem populated_pair_can_pack_before_owner : pair_early_pack true = true.
Proof. reflexivity. Qed.

Theorem early_packed_pair_preserves_map_refusal
    {Map Pack Result : Type} (finish : Map -> Pack -> Result)
    guarded rebuild packed :
  serial_map_after_pack finish guarded rebuild true None packed = guarded packed /\
  forall stale, serial_map_after_pack finish guarded rebuild false (Some stale) packed = rebuild.
Proof. split; reflexivity. Qed.

(* Fully packed pairs can enter the same live selection without a second
   owner acquisition. Both paths test authority at the selecting owner. *)
Definition pair_select_admitted (both_packed live : bool) :=
  if both_packed then live else (true && live).

Theorem one_owner_for_packed_pair_preserves_live_check packed live :
  pair_select_admitted packed live = live.
Proof. now destruct packed. Qed.

(* Only an already packed pair may skip the detached preparation stage.
   For a singleton, both predecessors must be empty. *)
Definition pair_keeps_owner singleton left_empty right_empty left_packed right_packed :=
  left_packed && right_packed && (negb singleton || (left_empty && right_empty)).

Theorem singleton_pair_keeps_owner_only_with_both_empty_packs le re lp rp :
  pair_keeps_owner true le re lp rp = true <->
    le = true /\ re = true /\ lp = true /\ rp = true.
Proof. now destruct le, re, lp, rp. Qed.

(* The two walks share a generation pin, not authority or observations.
   Failure of either walk does not suppress the other observation. *)
Definition paired_walk {Left Right : Type} (pinned : bool)
    (left : option Left) (right : option Right) :=
  if pinned then (left, right) else (None, None).

Theorem pair_needs_one_slot_with_a_disjoint_reader (used : nat) :
  used = 1 -> used + 1 <= 2 /\ ~(used + 2 <= 2).
Proof. lia. Qed.

Theorem shared_pair_pin_preserves_healthy_side {Map : Type} (map : option Map) :
  paired_walk true map (@None Map) = (map, None) /\
  paired_walk true (@None Map) map = (None, map).
Proof. now split. Qed.

(* Only bounded mirror walks with two independently verified current copies may
   use a detached map. The selecting owner compares both physical births. *)
Definition detached_mirror_map bounded pins left right equal live_left live_right :=
  bounded && pins && left && right && equal && live_left && live_right.

Theorem mirror_map_reuse_requires_both_copies_and_births bounded pins left right equal ll lr :
  detached_mirror_map bounded pins left right equal ll lr = true ->
  bounded = true /\ pins = true /\ left = true /\ right = true /\
  equal = true /\ ll = true /\ lr = true.
Proof. unfold detached_mirror_map; repeat rewrite andb_true_iff; tauto. Qed.

Theorem stale_mirror_map_cannot_publish bounded pins left right equal ll lr :
  ll = false \/ lr = false ->
  detached_mirror_map bounded pins left right equal ll lr = false.
Proof. intros [H | H]; unfold detached_mirror_map; rewrite H; now repeat rewrite andb_false_r. Qed.

(* The same per-map traversal bound now counts node pairs, including
   the root. A missing or stale observation on either member of a
   descendant pair makes the speculative map ineligible. *)
Definition mirror_walk_current nodes :=
  forallb (fun '(a, b) => a && b) nodes.

Theorem mirror_map_reuse_checks_every_descendant nodes left right :
  mirror_walk_current nodes = true -> In (left, right) nodes ->
  left = true /\ right = true.
Proof.
  unfold mirror_walk_current. rewrite forallb_forall.
  intros H member. specialize (H (left, right) member). now apply andb_true_iff in H.
Qed.

Theorem mirror_pair_work_bounded left_paths right_paths left right :
  left <= mounted_pin_budget left_paths -> right <= mounted_pin_budget right_paths ->
  2 * (1 + left + (1 + right)) <= 44.
Proof.
  unfold mounted_pin_budget, mounted_pinned_flush_descendants, mounted_guarded_flush_descendants.
  destruct (left_paths <=? 2), (right_paths <=? 2); lia.
Qed.

Theorem mirror_pair_wide_side_keeps_eight_paths paths descendants :
  2 < paths -> descendants <= mounted_pin_budget paths -> descendants <= 8.
Proof. apply mounted_wide_pin_preserves_capture_budget. Qed.

(* The serial permit is not conferred by the mirror pins. No permit means
   the guarded path, even if the bounded map fits. *)
Definition serial_mirror_detaches permit pins := permit && pins.

Theorem serial_mirror_needs_permit_and_pins permit pins :
  serial_mirror_detaches permit pins = true <-> permit = true /\ pins = true.
Proof. apply andb_true_iff. Qed.

(* A serial mirror shares the two-path verifier with the mounted pass.
   The extra two descendants are not available to three-path scans;
   only one pack holds this serial permit. *)
Theorem serial_mirror_work_bounded paths descendants :
  descendants <= mounted_pin_budget paths -> 2 * (1 + descendants) <= 22.
Proof. unfold mounted_pin_budget, mounted_pinned_flush_descendants, mounted_guarded_flush_descendants. destruct (_ <=? _); lia. Qed.

Theorem serial_mirror_wide_walk_keeps_old_bound paths descendants :
  2 < paths -> descendants <= mounted_pin_budget paths -> 2 * (1 + descendants) <= 18.
Proof. intros H F. pose proof (mounted_wide_pin_preserves_capture_budget paths descendants H F) as B. unfold mounted_guarded_flush_descendants in B. lia. Qed.

(* The mounted caller uses its existing preparation credit. Its selected
   predecessor still requires both current copies, even if a sibling publishes. *)
Definition mounted_mirror_reuses credit current_predecessor nodes :=
  credit && current_predecessor && mirror_walk_current nodes.

Theorem mounted_mirror_requires_credit_and_both_births credit current nodes left right :
  mounted_mirror_reuses credit current nodes = true -> In (left, right) nodes ->
  credit = true /\ current = true /\ left = true /\ right = true.
Proof.
  unfold mounted_mirror_reuses. rewrite !andb_true_iff.
  intros [[C P] N] edge. split; [exact C|]. split; [exact P|].
  now apply (mirror_map_reuse_checks_every_descendant nodes left right).
Qed.

(* Mounted mirrors may spend the two-path budget, but a third path
   or a standalone caller still has the smaller limit. *)
Definition mirror_map_budget mounted paths :=
  if mounted && (paths <=? 2) then 10 else 8.

Theorem mounted_mirror_wide_walk_needs_two_paths mounted paths nodes :
  8 < nodes -> nodes <= mirror_map_budget mounted paths ->
  mounted = true /\ paths <= 2 /\ 2 * (1 + nodes) <= 22.
Proof.
  unfold mirror_map_budget. intros H G.
  destruct (mounted && (paths <=? 2)) eqn:E; [|lia].
  apply andb_true_iff in E as [M P]. apply Nat.leb_le in P. repeat split; try assumption; lia.
Qed.

(* The standalone edit cannot finish its detached read stage until the
   whole mirror pin has dropped. An observation does not open admission. *)
Definition mirror_edit_rejoins left_pin right_pin turn_closed :=
  negb (left_pin || right_pin || turn_closed).

Theorem mirror_edit_rejoins_only_after_release_and_open left right closed :
  mirror_edit_rejoins left right closed = true ->
  left = false /\ right = false /\ closed = false.
Proof. now destruct left, right, closed. Qed.

(* A bounded edit consumes the two-path observation as a whole. A stale
   peer on either path leaves all fresh leaves for guarded recapture. *)
Definition mirror_edit_reuse {Plan : Type} current nodes (plan : Plan) :=
  if current && mirror_walk_current nodes then Some plan else None.

Theorem mirror_edit_stale_peer_discards_plan {Plan : Type}
    current nodes (plan : Plan) left :
  In (left, false) nodes -> mirror_edit_reuse current nodes plan = None.
Proof.
  intro bad. unfold mirror_edit_reuse.
  destruct (current && mirror_walk_current nodes) eqn:E; [|reflexivity].
  apply andb_true_iff in E as [_ live].
  destruct (mirror_map_reuse_checks_every_descendant nodes left false live bad) as [_ H].
  discriminate.
Qed.

Theorem mirror_mounted_edit_read_bound depth :
  depth <= 5 -> 2 * (1 + 2 * depth + 2) <= 26.
Proof. lia. Qed.

(* Only a current bounded clean observation can select mirror spans.
   The guarded payload reader is not replaced by the metadata pins. *)
Definition mirror_read_spans {Spans : Type}
    clean bounded current nodes (spans : Spans) :=
  if clean && bounded && current && mirror_walk_current nodes
  then Some spans else None.

Theorem mirror_read_reuse_needs_exact_leaf_and_peer {Spans : Type}
    clean bounded current nodes (spans : Spans) left right :
  mirror_read_spans clean bounded current nodes spans = Some spans ->
  In (left, right) nodes ->
  clean = true /\ bounded = true /\ current = true /\ left = true /\ right = true.
Proof.
  unfold mirror_read_spans.
  destruct (clean && bounded && current && mirror_walk_current nodes) eqn:E; [|discriminate].
  intros _ membership. apply andb_true_iff in E as [E N].
  apply andb_true_iff in E as [E C]. apply andb_true_iff in E as [A B].
  repeat split; try assumption;
  destruct (mirror_map_reuse_checks_every_descendant nodes left right N membership); assumption.
Qed.

(* Mounted mirror admission permits at most two leaves and five levels
   below the root. A finished walk has dropped both pins. *)
Definition mounted_mirror_read_ready depth leaves within_budget left_pin right_pin :=
  (depth <=? 5) && (leaves <=? 2) && within_budget && negb (left_pin || right_pin).

Theorem mounted_mirror_read_rejoins_only_bounded_and_unpinned
    depth leaves within_budget left_pin right_pin :
  mounted_mirror_read_ready depth leaves within_budget left_pin right_pin = true ->
  depth <= 5 /\ leaves <= 2 /\ within_budget = true /\
  left_pin = false /\ right_pin = false.
Proof.
  unfold mounted_mirror_read_ready.
  intros E. apply andb_true_iff in E as [E pins].
  apply andb_true_iff in E as [E budget]. apply andb_true_iff in E as [depth_ok leaves_ok].
  apply Nat.leb_le in depth_ok. apply Nat.leb_le in leaves_ok.
  apply negb_true_iff in pins. apply orb_false_iff in pins.
  tauto.
Qed.

(* The read selects the preferred target from matching current receipt
   copies. The pin protects its exact frame, not the right to return bytes. *)
Definition mirror_payload_result {A : Type}
    receipts_agree current bound pinned whole_valid (bytes : A) :=
  if receipts_agree && current && bound && pinned && whole_valid
  then Some bytes else None.

Theorem mirror_payload_requires_selected_and_verified_frame {A : Type}
    receipts current bound pinned whole_valid (bytes : A) :
  mirror_payload_result receipts current bound pinned whole_valid bytes = Some bytes ->
  receipts = true /\ current = true /\ bound = true /\ pinned = true /\ whole_valid = true.
Proof.
  now destruct receipts, current, bound, pinned, whole_valid.
Qed.

Theorem mirror_bad_whole_allocation_leaves_reply_to_fallback {A : Type}
    receipts current bound pinned (bytes : A) :
  mirror_payload_result receipts current bound pinned false bytes = None.
Proof. unfold mirror_payload_result. now rewrite andb_false_r. Qed.

(* The owner captures both current births before either receipt read.
   A detached observation cannot choose a target until the copies agree. *)
Definition mirror_payload_target current left_pin right_pin agreed (preferred : bool) :=
  if current && left_pin && right_pin && agreed then Some preferred else None.

Theorem mirror_payload_target_needs_both_pins_and_agreement
    current left_pin right_pin agreed preferred selected :
  mirror_payload_target current left_pin right_pin agreed preferred = Some selected ->
  current = true /\ left_pin = true /\ right_pin = true /\ agreed = true /\ selected = preferred.
Proof. now destruct current, left_pin, right_pin, agreed; simpl; intros E; try discriminate; inversion E. Qed.

(* The selected pin follows the payload. A refusal retains neither pin
   when returning to the guarded reader. *)
Definition mirror_payload_pins (selected : option bool) :=
  match selected with
  | Some true => (true, false)
  | Some false => (false, true)
  | None => (false, false)
  end.

Theorem mirror_payload_refusal_drops_both_pins :
  mirror_payload_pins None = (false, false).
Proof. reflexivity. Qed.

(* The checked map and leaf supply the padding. A refusal of the only
   overlapping allocation cannot turn the entire request into zeros. *)
Definition mirror_padded_read prefix suffix (payload : option (list nat)) :=
  option_map (fun bytes => (prefix ++ bytes ++ suffix)%list) payload.

Theorem mirror_padded_read_only_pads_verified_bytes prefix suffix payload reply :
  mirror_padded_read prefix suffix payload = Some reply ->
  exists bytes, payload = Some bytes /\ reply = (prefix ++ bytes ++ suffix)%list.
Proof. destruct payload; cbn; intros H; [inversion H; eauto|discriminate]. Qed.

(* Count spans only inside the requested portions of the two verified
   leaves. A cross-leaf plan still pins just one full allocation. *)
Definition mirror_cross_leaf_payload standalone left right :=
  standalone && ((left =? 1) && (right =? 0) || (left =? 0) && (right =? 1)).

Theorem mirror_cross_leaf_payload_uses_one_allocation standalone left right :
  mirror_cross_leaf_payload standalone left right = true ->
  standalone = true /\ left + right = 1.
Proof.
  unfold mirror_cross_leaf_payload. rewrite andb_true_iff, orb_true_iff.
  intros [Local Either]. split; [exact Local|].
  destruct Either as [H | H]; apply andb_true_iff in H as [L R];
    apply Nat.eqb_eq in L, R; lia.
Qed.

(* The two allocations share one read lease per member. Both receipt
   pairs and both whole payloads must verify before returning either slice. *)
Definition mirror_two_payloads {A : Type} left_pin right_pin (first second : option A) :=
  match first, second with
  | Some a, Some b => if left_pin && right_pin then Some (a, b) else None
  | _, _ => None
  end.

Theorem mirror_second_payload_refusal_discards_first {A : Type} left_pin right_pin (first : option A) :
  mirror_two_payloads left_pin right_pin first None = None.
Proof. now destruct first. Qed.

Theorem mirror_two_payloads_share_exactly_two_member_pins {A : Type}
    left_pin right_pin (first second : option A) a b :
  mirror_two_payloads left_pin right_pin first second = Some (a, b) ->
  left_pin = true /\ right_pin = true /\ first = Some a /\ second = Some b.
Proof. destruct left_pin, right_pin, first, second; cbn; intros H; try discriminate; now inversion H. Qed.

(* One span on each side uses the same payload plan and at most one
   intervening hole block. The request starts inside the first span and
   ends inside the second. Both coordinates are in the same range. *)
Definition mirror_two_span_fits start stop left_start left_end right_start right_end :=
  (left_start <=? start) && (start <? left_end) &&
  (left_end <=? right_start) && (right_start - left_end <=? 1) &&
  (right_start <? stop) && (stop <=? right_end).

Theorem mirror_two_span_partition start stop left_start left_end right_start right_end :
  mirror_two_span_fits start stop left_start left_end right_start right_end = true ->
  right_start - left_end <= 1 /\
  stop - start = (left_end - start) + (right_start - left_end) + (stop - right_start).
Proof.
  unfold mirror_two_span_fits. repeat rewrite andb_true_iff.
  intros [[[[[L S] G] B] E] R].
  apply Nat.leb_le in L, G, B, R. apply Nat.ltb_lt in S, E. lia.
Qed.

(* The caller has proved that only these two spans intersect the read.
   Clip the data to their outside edges; the interior gap is unchanged. *)
Theorem mirror_padded_pair_partition start stop left_start left_end right_start right_end :
  left_start < left_end -> right_start < right_end ->
  start < left_end -> right_start < stop ->
  left_end <= right_start -> right_start - left_end <= 1 ->
  let first := Nat.max start left_start in
  let last := Nat.min stop right_end in
  first < left_end /\ right_start < last /\ right_start - left_end <= 1 /\
  stop - start = (first - start) + (left_end - first) +
    (right_start - left_end) + (last - right_start) + (stop - last).
Proof. cbn. lia. Qed.

(* Both carriers assemble the padded reply only after both allocations
   verify using the existing pair of member pins. *)
Definition mirror_padded_reply left_pin right_pin first second before gap after :=
  match mirror_two_payloads left_pin right_pin first second with
  | Some (a, b) => Some (repeat 0 before ++ a ++ repeat 0 gap ++ b ++ repeat 0 after)
  | None => None
  end.

Theorem mirror_padded_reply_requires_both_allocations left_pin right_pin first second before gap after bytes :
  mirror_padded_reply left_pin right_pin first second before gap after = Some bytes ->
  exists a b, left_pin = true /\ right_pin = true /\ first = Some a /\ second = Some b /\
    bytes = repeat 0 before ++ a ++ repeat 0 gap ++ b ++ repeat 0 after.
Proof.
  unfold mirror_padded_reply, mirror_two_payloads.
  destruct left_pin, right_pin, first, second; cbn; intros H; try discriminate.
  inversion H. do 2 eexists. repeat split.
Qed.

(* With the owner held, repeating a verified map read at the same
   reference gives the same choice for each path. Refusal is not absence. *)
Definition guarded_pair_prefix {Node Leaf : Type} (load : option Node)
    (left right : Node -> option Leaf) :=
  match load with
  | Some node => Some (left node, right node)
  | None => None
  end.

Theorem one_guarded_prefix_matches_two_walks {Node Leaf : Type}
    (load : option Node) (left right : Node -> option Leaf) :
  guarded_pair_prefix load left right =
  match load, load with
  | Some a, Some b => Some (left a, right b)
  | _, _ => None
  end.
Proof. now destruct load. Qed.

(* Private packing changes neither the selected root nor whether the
   owner may publish. A ready pack still needs the checks and the barrier. *)
Definition mounted_pack_selects packed predecessor_current credit barrier :=
  packed && predecessor_current && credit && barrier.

Theorem mounted_pack_alone_cannot_select packed predecessor_current credit :
  mounted_pack_selects packed predecessor_current credit false = false.
Proof. unfold mounted_pack_selects. now rewrite andb_false_r. Qed.

(* An offered pack can join. A private pack cannot block serial
   publication, but it does not free the slot for a new pair. *)
Definition flush_pair_join (offered : bool) := offered.
Definition flush_pair_draining leader_live follower_live := leader_live || follower_live.

Theorem unoffered_flush_is_not_a_publication_dependency :
  flush_pair_join false = false.
Proof. reflexivity. Qed.

Theorem flush_pair_reopens_only_after_both_leave leader_live follower_live :
  flush_pair_draining leader_live follower_live = false ->
  leader_live = false /\ follower_live = false.
Proof. now destruct leader_live, follower_live. Qed.

(* A lone paid pack can move from the pair slot to the existing
   serial slot. A draining follower or occupied serial slot forbids it. *)
Definition transfer_lone_flush draining serial_busy :=
  if draining || serial_busy then (true, serial_busy) else (false, true).

Theorem reopened_pair_slot_keeps_serial_credit draining busy serial :
  transfer_lone_flush draining busy = (false, serial) ->
  draining = false /\ busy = false /\ serial = true.
Proof. now destruct draining, busy; cbn; intros H; inversion H. Qed.

(* A rejected observation is not permission to use even its healthy
   first path. The guarded split produces one complete reply or no bytes. *)
Theorem mirror_read_stale_second_path_discards_both {Spans : Type}
    clean bounded current prefix suffix (spans : Spans) left :
  mirror_read_spans clean bounded current (prefix ++ (left, false) :: suffix) spans = None.
Proof.
  destruct (mirror_read_spans clean bounded current
    (prefix ++ (left, false) :: suffix) spans) as [selected|] eqn:E; [|reflexivity].
  assert (selected = spans) by (unfold mirror_read_spans in E;
    destruct (clean && bounded && current && mirror_walk_current (prefix ++ (left, false) :: suffix)); congruence).
  subst selected.
  assert (I : In (left, false) (prefix ++ (left, false) :: suffix))
    by (apply in_or_app; right; simpl; auto).
  destruct (mirror_read_reuse_needs_exact_leaf_and_peer clean bounded current _ spans left false E I)
    as [_ [_ [_ [_ F]]]]. discriminate.
Qed.

Definition guarded_mirror_split {Block : Type} (left right : option (list Block)) :=
  match left, right with
  | Some l, Some r => Some (l ++ r)
  | _, _ => None
  end.

Theorem mirror_split_never_replies_with_only_the_first_leaf {Block : Type}
    (left : option (list Block)) :
  guarded_mirror_split left None = None.
Proof. now destruct left. Qed.

(* When every requested block has an admitted edit, the old image is
   irrelevant. A zero is an edit just like a nonzero replacement. *)
Definition fully_staged {Block : Type} (edit : nat -> option Block) blocks :=
  forallb (fun block => match edit block with Some _ => true | None => false end) blocks.

Theorem staged_read_ignores_predecessor {Block : Type}
    (left right : nat -> Block) (edit : nat -> option Block) blocks :
  fully_staged edit blocks = true ->
  map (fun b => match edit b with Some v => v | None => left b end) blocks =
  map (fun b => match edit b with Some v => v | None => right b end) blocks.
Proof.
  induction blocks as [|block rest IH]; [reflexivity|].
  simpl. destruct (edit block); [|discriminate].
  intro H. now rewrite (IH H).
Qed.

(* The export fixes the authenticated committed map and its own overlay.
   A map-less predecessor with no staged edits has only zero blocks. *)
Definition empty_export_read {Block : Type} (zero : Block)
    (committed staged : nat -> option Block) blocks :=
  map (fun b => match staged b with
                | Some v => v
                | None => match committed b with Some v => v | None => zero end
                end) blocks.

Theorem untouched_empty_export_read {Block : Type} (zero : Block) blocks :
  empty_export_read zero (fun _ => None) (fun _ => None) blocks =
  repeat zero (length blocks).
Proof. induction blocks; simpl; congruence. Qed.

Theorem mapless_export_read_uses_staged_or_zero {Block : Type}
    (zero : Block) (staged : nat -> option Block) blocks :
  empty_export_read zero (fun _ => None) staged blocks =
  map (fun b => match staged b with Some v => v | None => zero end) blocks.
Proof. reflexivity. Qed.

(* The export can omit a payload read only for an edited block or a block
   absent from the captured base. A miss in the edit list alone is not zero. *)
Definition overlay_without_payload {Block : Type} (zero : Block)
    (committed staged : option Block) : option Block :=
  match staged, committed with
  | Some v, _ => Some v
  | None, None => Some zero
  | None, Some _ => None
  end.

Theorem overlay_without_payload_matches_read {Block : Type}
    (zero : Block) committed staged result :
  overlay_without_payload zero committed staged = Some result ->
  empty_export_read zero (fun _ => committed) (fun _ => staged) [0] = [result].
Proof. destruct staged, committed; simpl; congruence. Qed.

(* The deepest standalone FLUSH uses one predecessor path. It keeps
   the same authority and freshness test before any publication. *)
Definition deepest_flush_walk standalone same_bottom := standalone && same_bottom.

Theorem deepest_flush_is_bounded_and_rechecks_births standalone same_bottom owner root births :
  deepest_flush_walk standalone same_bottom && owner && root && forallb (fun live => live) births = true ->
  standalone = true /\ same_bottom = true /\ 1 + 5 <= 1 + 6 /\
  owner = true /\ root = true /\ (forall birth, In birth births -> birth = true).
Proof.
  unfold deepest_flush_walk. rewrite !andb_true_iff, forallb_forall.
  intros H. repeat split; try tauto; lia.
Qed.

(* At root level five there are five interior nodes per path.
   Two bottom nodes fit the existing capture bound with two shared ancestors. *)
Theorem deepest_two_path_flush_budget shared :
  shared <= 4 -> (5 + (5 - shared) <= 8 <-> 2 <= shared).
Proof. lia. Qed.

(* Standalone FLUSH can detach the existing eight-descendant capture.
   The mounted path keeps its earlier four-node admission limit. *)
Definition flush_walk_budget (standalone : bool) := if standalone then 8 else 4.

Theorem standalone_shallower_flush_walk_fits level split :
  level <= 4 -> split <= 2 -> level + split <= flush_walk_budget true.
Proof. simpl. lia. Qed.

Theorem flush_walk_budget_stays_bounded standalone used :
  used <= flush_walk_budget standalone -> used <= 8.
Proof. destruct standalone; simpl; lia. Qed.

(* A two-level map selects three distinct root edges in one bounded
   observation. No predecessor is usable until the live owner agrees. *)
Definition three_bottom_flush standalone (level : nat) distinct root a b c :=
  standalone && (level =? 1) && distinct && root && a && b && c.

Theorem three_bottom_flush_requires_current_distinct_nodes standalone level distinct root a b c :
  three_bottom_flush standalone level distinct root a b c = true ->
  standalone = true /\ level = 1 /\ distinct = true /\ root = true /\
  a = true /\ b = true /\ c = true /\ 3 <= 6.
Proof.
  unfold three_bottom_flush. rewrite !andb_true_iff, Nat.eqb_eq.
  intros H. repeat split; try tauto; lia.
Qed.

(* One verified two-level root may name up to six touched bottom nodes.
   The plan cannot use captured nodes after any observed birth changes. *)
Definition bounded_bottom_flush standalone (level width : nat) distinct root births :=
  standalone && (level =? 1) && (width <=? 6) && distinct && root && forallb (fun live => live) births.

Theorem bounded_bottom_flush_checks_width_and_births standalone level width distinct root births :
  bounded_bottom_flush standalone level width distinct root births = true ->
  standalone = true /\ level = 1 /\ width <= 6 /\ distinct = true /\ root = true /\
  (forall birth, In birth births -> birth = true).
Proof.
  unfold bounded_bottom_flush. rewrite !andb_true_iff, Nat.eqb_eq, Nat.leb_le, forallb_forall.
  tauto.
Qed.

(* Each touched bottom node consumes one slot; each distinct parent
   consumes another, including possible absences priced before media I/O. *)
Definition three_level_flush_fits standalone bottom parents :=
  standalone && (bottom =? 3) && (bottom + parents <=? 6).

Theorem three_level_flush_counts_parent_slots standalone bottom parents :
  three_level_flush_fits standalone bottom parents = true ->
  standalone = true /\ bottom = 3 /\ parents <= 3 /\ bottom + parents <= 6.
Proof.
  unfold three_level_flush_fits. rewrite !andb_true_iff, Nat.eqb_eq, Nat.leb_le.
  intros H. repeat split; try tauto; lia.
Qed.

(* Three distinct bottom prefixes with a common ancestor at each higher
   level consume three slots at the bottom and one per higher level. *)
Theorem shared_parent_flush_budget (level : nat) :
  1 <= level -> (3 + (level - 1) <= 8 <-> level <= 6).
Proof. lia. Qed.

(* The two mask words describe only the borrowed payload, not a media view.
   Index 64 starts the second word without reusing bits of the first word. *)
Theorem split_write_mask_matches_payload first second index :
  nth_error (map classify_volume_block first ++ map classify_volume_block second) index =
  option_map classify_volume_block (nth_error (first ++ second) index).
Proof. rewrite <- map_app. apply nth_error_map. Qed.

(* An admitted request of up to 128 blocks cannot leave its second leaf. *)
Theorem standalone_write_stays_within_two_leaves start count :
  start < 256 -> count <= 128 -> start + count <= 2 * 256.
Proof. lia. Qed.

(* The carrier can submit a full leaf of data even at an unaligned offset.
   Extending classification to that limit still touches at most two leaves. *)
Theorem full_standalone_write_stays_within_two_leaves start count :
  start < 256 -> count <= 256 -> start + count <= 2 * 256.
Proof. lia. Qed.

Theorem full_write_mask_matches_payload first second third fourth index :
  nth_error (map classify_volume_block first ++ map classify_volume_block second ++
             map classify_volume_block third ++ map classify_volume_block fourth) index =
  option_map classify_volume_block (nth_error (first ++ second ++ third ++ fourth) index).
Proof. rewrite <- !map_app. apply nth_error_map. Qed.

(* A planned zero decides occupancy from the same live logical base as
   guarded admission. Extending the size bound does not allocate holes. *)
Definition zero_keeps_mapping preserve mapped := preserve && mapped.

Theorem full_standalone_zero_matches_guarded start count preserve captured live :
  start < 256 -> count <= 256 -> captured = live ->
  start + count <= 2 * 256 /\
  zero_keeps_mapping preserve captured = zero_keeps_mapping preserve live /\
  zero_keeps_mapping false live = false /\ zero_keeps_mapping true live = live.
Proof. intros Hstart Hcount ->. repeat split; lia. Qed.

(* One carrier-sized mapless read splits into at most two leaf slices.
   Splitting does not change the order or the source of any returned block. *)
Theorem full_mapless_read_matches_slices {Block : Type} (zero : Block)
    (staged : nat -> option Block) blocks (left : nat) :
  empty_export_read zero (fun _ => None) staged blocks =
  empty_export_read zero (fun _ => None) staged (firstn left blocks) ++
  empty_export_read zero (fun _ => None) staged (skipn left blocks).
Proof. unfold empty_export_read. rewrite <- map_app, firstn_skipn. reflexivity. Qed.

(* Each requested block must independently be supplied by a staged edit
   (including a tombstone represented as zero) or a known hole. *)
Theorem full_staged_read_matches_guarded {Block : Type} (zero : Block)
    (committed staged : nat -> option Block) blocks result :
  Forall2 (fun block value =>
    overlay_without_payload zero (committed block) (staged block) = Some value)
    blocks result ->
  empty_export_read zero committed staged blocks = result.
Proof.
  intros H. induction H as [|block value blocks result Hblock _ IH].
  - reflexivity.
  - cbn [empty_export_read map]. f_equal; [|exact IH].
    destruct (staged block), (committed block); cbn in Hblock; congruence.
Qed.

(* Verify one allocation slice first; only the authenticated map can say
   that the prefix and suffix are holes. Padding never masks failed I/O. *)
Definition padded_volume_read {Block : Type} (zero : Block) before after payload :=
  option_map (fun bytes => repeat zero before ++ bytes ++ repeat zero after) payload.

Theorem padded_volume_read_requires_verified_slice {Block : Type} (zero : Block)
    before after slice result :
  padded_volume_read zero before after slice = Some result ->
  exists bytes, slice = Some bytes /\
    result = repeat zero before ++ bytes ++ repeat zero after /\
    length result = before + length bytes + after.
Proof.
  destruct slice as [bytes|]; cbn [padded_volume_read option_map]; try discriminate.
  intros H. inversion H; subst. exists bytes. repeat split.
  rewrite !app_length, !repeat_length. lia.
Qed.

(* Assemble a sparse reply only after both whole allocations verify. *)
Definition padded_volume_pair {Block : Type} (zero : Block) before gap after
    (left right : option (list Block)) :=
  match left, right with
  | Some l, Some r => Some (repeat zero before ++ l ++ repeat zero gap ++ r ++ repeat zero after)
  | _, _ => None
  end.

Theorem padded_volume_pair_requires_both_slices {Block : Type} (zero : Block)
    before gap after left right result :
  padded_volume_pair zero before gap after left right = Some result ->
  exists l r, left = Some l /\ right = Some r /\
    length result = before + length l + gap + length r + after.
Proof.
  destruct left as [l|], right as [r|]; cbn [padded_volume_pair]; try discriminate.
  intros H. inversion H; subst. exists l, r. repeat split.
  rewrite !app_length, !repeat_length. lia.
Qed.

(* Translate the right-leaf coordinates before computing the reply gap.
   Two disjoint leaf slices charge the same bytes as their joined reply. *)
Theorem cross_leaf_padding_preserves_length (start left_start left_end boundary right_start right_end stop : nat) :
  start <= left_start -> left_start <= left_end -> left_end <= boundary ->
  right_start <= right_end -> boundary + right_end <= stop ->
  (left_start - start) + (left_end - left_start) +
  (boundary + right_start - left_end) + (right_end - right_start) +
  (stop - (boundary + right_end)) = stop - start.
Proof. lia. Qed.

(* The far leaf may be padded only when the authenticated walk says it is
   absent. A present leaf is not evidence that its requested range is zero. *)
Definition cross_absent_read {Block : Type} (zero : Block) (absent hole_left : bool) holes before after slice :=
  if absent then
    if hole_left then padded_volume_read zero (holes + before) after slice
    else padded_volume_read zero before (after + holes) slice
  else None.

Theorem cross_absent_read_matches_slices {Block : Type} (zero : Block)
    absent hole_left holes before after slice result :
  cross_absent_read zero absent hole_left holes before after slice = Some result ->
  absent = true /\ exists bytes, slice = Some bytes /\
    length result = holes + before + length bytes + after.
Proof.
  destruct absent, hole_left; cbn [cross_absent_read]; try discriminate;
    intros H; split; [reflexivity| | reflexivity | ];
    apply padded_volume_read_requires_verified_slice in H;
    destruct H as [bytes [Hslice [_ Hlength]]]; exists bytes; split; [exact Hslice|lia|exact Hslice|lia].
Qed.

(* A verified absent leaf has the same coverage as an authenticated leaf
   with no overlapping spans; a failed check has neither kind of evidence. *)
Definition verified_hole (leaf : option (list nat)) :=
  match leaf with Some [] => true | _ => false end.

Theorem full_verified_hole_matches_guarded {Block : Type} (zero : Block)
    (committed : nat -> option Block) left right left_spans right_spans :
  (left_spans = Some [] -> forall block, In block left -> committed block = None) ->
  (right_spans = Some [] -> forall block, In block right -> committed block = None) ->
  verified_hole left_spans && verified_hole right_spans = true ->
  empty_export_read zero committed (fun _ => None) (left ++ right) =
    repeat zero (length left + length right).
Proof.
  intros Hleft Hright H.
  apply andb_true_iff in H as [Hl Hr].
  destruct left_spans as [[|l ls]|], right_spans as [[|r rs]|]; try discriminate.
  specialize (Hleft eq_refl). specialize (Hright eq_refl).
  unfold empty_export_read. rewrite <- app_length.
  transitivity (map (fun _ => zero) (left ++ right)).
  - apply map_ext_in. intros block Hin. apply in_app_or in Hin as [Hin|Hin].
    + now rewrite (Hleft block Hin).
    + now rewrite (Hright block Hin).
  - induction (left ++ right); simpl; congruence.
Qed.

(* Translate both slices from the same leaf. The translation changes the
   outer padding, not the verified slices or the hole between them. *)
Theorem same_leaf_pair_in_cross_leaf_reply
    (start origin first_start first_end second_start second_end stop : nat) :
  start <= origin + first_start -> first_start <= first_end ->
  first_end <= second_start -> second_start <= second_end -> origin + second_end <= stop ->
  (origin + first_start - start) + (first_end - first_start) +
  (second_start - first_end) + (second_end - second_start) +
  (stop - (origin + second_end)) = stop - start.
Proof. lia. Qed.

(* Either a verified absent leaf or a present leaf with no overlapping
   spans permits padding. A failed walk and a nonempty overlap do not. *)
Definition padding_from_verified_hole {Block : Type} (zero : Block) coverage before after slice :=
  if verified_hole coverage then padded_volume_read zero before after slice else None.

Theorem padding_from_verified_hole_requires_empty_coverage {Block : Type}
    (zero : Block) coverage before after slice result :
  padding_from_verified_hole zero coverage before after slice = Some result ->
  coverage = Some [] /\ exists bytes, slice = Some bytes /\
    result = repeat zero before ++ bytes ++ repeat zero after.
Proof.
  destruct coverage as [[|block spans]|]; cbn [padding_from_verified_hole verified_hole]; try discriminate.
  intros H. split; [reflexivity|].
  apply padded_volume_read_requires_verified_slice in H.
  destruct H as [bytes [Hslice [Hresult _]]]. now exists bytes.
Qed.

(* Mounted and standalone single-span selection use the same checked
   hole coverage. Neither an unverified neighbor nor an unverified
   allocation can supply any part of the output. *)
Corollary one_mirror_span_beside_hole_requires_both_observations
    coverage before after (slice result : list nat) :
  padding_from_verified_hole 0 coverage before after (Some slice) = Some result ->
  coverage = Some [] /\ result = repeat 0 before ++ slice ++ repeat 0 after.
Proof.
  intros H. apply padding_from_verified_hole_requires_empty_coverage in H.
  destruct H as [C [bytes [S R]]]. now inversion S.
Qed.

(* One verified allocation can supply two slices. An equal key alone
   does not establish that the spans bind the same bytes and length. *)
Definition shared_allocation_pair {Block : Type} (zero : Block) (same_binding : bool)
    before gap after first_start first_len second_start second_len verified :=
  if same_binding then
    option_map (fun bytes =>
      repeat zero before ++ firstn first_len (skipn first_start bytes) ++ repeat zero gap ++
      firstn second_len (skipn second_start bytes) ++ repeat zero after) verified
  else None.

Theorem shared_pair_matches_one_verified_allocation {Block : Type} (zero : Block)
    (same_binding : bool) before gap after first_start first_len second_start second_len verified result :
  shared_allocation_pair zero same_binding before gap after
    first_start first_len second_start second_len verified = Some result ->
  same_binding = true /\ exists bytes, verified = Some bytes /\
    padded_volume_pair zero before gap after
      (Some (firstn first_len (skipn first_start bytes)))
      (Some (firstn second_len (skipn second_start bytes))) = Some result.
Proof.
  destruct same_binding, verified as [bytes|]; cbn [shared_allocation_pair option_map]; try discriminate.
  intros H. split; [reflexivity|]. exists bytes. split; [reflexivity|exact H].
Qed.

(* Short replies can share a whole-allocation check only for the standalone
   carrier and an exact common binding. Their assembly is size-independent. *)
Definition short_shared_read standalone same_binding := standalone && same_binding.

Theorem short_shared_read_requires_authority_and_binding standalone same_binding :
  short_shared_read standalone same_binding = true ->
  standalone = true /\ same_binding = true.
Proof. apply andb_true_iff. Qed.

(* One verified allocation may supply any bounded collection of slices.
   There is no reply without both the common binding and verified bytes. *)
Definition shared_span_read {Block : Type} (zero : Block) bindings
    (sections : list (nat * nat * nat)) tail verified :=
  if forallb (fun binding => binding) bindings then
    option_map (fun bytes =>
      flat_map (fun '(gap, start, count) =>
        repeat zero gap ++ firstn count (skipn start bytes)) sections ++ repeat zero tail) verified
  else None.

Theorem shared_span_read_requires_verified_allocation {Block : Type} (zero : Block)
    bindings sections tail verified result :
  shared_span_read zero bindings sections tail verified = Some result ->
  Forall (fun binding => binding = true) bindings /\
  exists bytes, verified = Some bytes /\
    result = flat_map (fun '(gap, start, count) =>
      repeat zero gap ++ firstn count (skipn start bytes)) sections ++ repeat zero tail.
Proof.
  unfold shared_span_read.
  destruct (forallb (fun binding => binding) bindings) eqn:H; try discriminate.
  destruct verified as [bytes|]; cbn [option_map]; try discriminate.
  intros Hresult. inversion Hresult; subst.
  split.
  - apply Forall_forall. exact (proj1 (forallb_forall _ _) H).
  - now exists bytes.
Qed.

(* Scatter may reuse either of two bindings. Even a slice from the first
   allocation is not returned if the second allocation failed verification. *)
Definition two_allocation_scatter {Block : Type} (zero : Block)
    (sections : list (bool * (nat * nat * nat))) tail
    (left right : option (list Block)) :=
  match left, right with
  | Some l, Some r => Some (flat_map (fun (section : bool * (nat * nat * nat)) => let '(use_right, (gap, start, count)) := section in
      repeat zero gap ++ firstn count (skipn start (if use_right then r else l))) sections ++
      repeat zero tail)
  | _, _ => None
  end.

Theorem two_allocation_scatter_requires_both {Block : Type} (zero : Block)
    sections tail left right result :
  two_allocation_scatter zero sections tail left right = Some result ->
  exists l r, left = Some l /\ right = Some r /\
    result = flat_map (fun (section : bool * (nat * nat * nat)) => let '(use_right, (gap, start, count)) := section in
      repeat zero gap ++ firstn count (skipn start (if use_right then r else l))) sections ++ repeat zero tail.
Proof.
  destruct left as [l|], right as [r|]; cbn [two_allocation_scatter]; try discriminate.
  intros H. inversion H. now exists l, r.
Qed.

(* Map verification establishes which spans overlap each half. Translate
   the right leaf's local destinations, without changing its source slices. *)
Theorem cross_leaf_scatter_keeps_destinations
    (request boundary right_start right_len stop : nat) :
  request <= boundary -> boundary + right_start + right_len <= stop ->
  boundary + right_start - request = boundary - request + right_start /\
  (boundary - request + right_start) + right_len <= stop - request.
Proof. lia. Qed.

(* The short contiguous path keeps priority. A guarded caller cannot
   substitute a scatter result when its original plan declines. *)
Definition short_cross_leaf_read {Reply : Type} (standalone : bool)
    (contiguous scatter : option Reply) :=
  match contiguous with
  | Some reply => Some reply
  | None => if standalone then scatter else None
  end.

Theorem short_cross_leaf_read_preserves_precedence {Reply : Type} standalone
    (contiguous scatter : option Reply) reply :
  short_cross_leaf_read standalone contiguous scatter = Some reply ->
  contiguous = Some reply \/
  (contiguous = None /\ standalone = true /\ scatter = Some reply).
Proof. destruct contiguous, standalone; cbn [short_cross_leaf_read]; intuition congruence. Qed.

(* The same-leaf fallback obeys the same precedence as the cross-leaf
   path, and admits sparse pairs only within the allocation bound. *)
Theorem short_same_leaf_pair_requires_bound {Reply : Type} standalone allocations
    (contiguous sparse : option Reply) reply :
  short_cross_leaf_read standalone contiguous
    (if allocations <=? 2 then sparse else None) = Some reply ->
  contiguous = Some reply \/
  (contiguous = None /\ standalone = true /\ allocations <= 2 /\ sparse = Some reply).
Proof.
  intros H. apply short_cross_leaf_read_preserves_precedence in H as [H|[Hc [Hs Hb]]].
  - now left.
  - destruct (allocations <=? 2) eqn:E; try discriminate.
    apply Nat.leb_le in E. now right.
Qed.

(* A present leaf with no overlapping spans has the same coverage as a
   verified absent leaf. No sibling leaf need be consulted. *)
Theorem single_verified_hole_matches_guarded {Block : Type} (zero : Block)
    (committed : nat -> option Block) blocks spans :
  (spans = Some [] -> forall block, In block blocks -> committed block = None) ->
  verified_hole spans = true ->
  empty_export_read zero committed (fun _ => None) blocks = repeat zero (length blocks).
Proof.
  intros Hcoverage Hhole.
  assert (Hempty : forall block, In block (@nil nat) -> committed block = None).
  { simpl. tauto. }
  assert (Hboth : verified_hole spans && verified_hole (Some []) = true).
  { now rewrite Hhole. }
  pose proof (full_verified_hole_matches_guarded zero committed blocks [] spans (Some [])
    Hcoverage (fun _ => Hempty) Hboth) as Hread.
  now rewrite app_nil_r, Nat.add_0_r in Hread.
Qed.

(* The two local edit paths can share only the root. The same bound
   admits all supported splits regardless of carrier. It grants no
   authority to use an observation after the pin is released. *)
Definition edit_walk_budget := 10.

Theorem local_edit_two_paths_fit depth split :
  split <= depth -> depth <= 5 -> depth + split <= edit_walk_budget.
Proof. unfold edit_walk_budget. lia. Qed.

Theorem edit_walk_requires_current_path used root branches leaves :
  (used <=? edit_walk_budget) && root &&
    forallb (fun live => live) branches && forallb (fun live => live) leaves = true ->
  used <= edit_walk_budget /\ root = true /\
  (forall birth, In birth (branches ++ leaves) -> birth = true).
Proof.
  rewrite !andb_true_iff, Nat.leb_le, !forallb_forall.
  intros [[[Hbudget Hroot] Hbranches] Hleaves].
  repeat split; auto.
  intros birth Hin. apply in_app_or in Hin as [Hin|Hin]; auto.
Qed.

(* The two read paths share the root, but need not share any interior
   nodes. Every observation must still match after the pin is released. *)
Definition clean_read_map_budget (standalone : bool) := if standalone then 10 else 0.

Theorem standalone_clean_read_paths_fit depth right_path :
  right_path <= depth -> depth <= 5 -> depth + right_path <= clean_read_map_budget true.
Proof. simpl. lia. Qed.

Theorem full_clean_read_walk_requires_current_nodes standalone used root branches leaves :
  (6 <? used) && (used <=? clean_read_map_budget standalone) && root &&
    forallb (fun live => live) branches && forallb (fun live => live) leaves = true ->
  standalone = true /\ used <= 10 /\ root = true /\
  (forall birth, In birth (branches ++ leaves) -> birth = true).
Proof.
  rewrite !andb_true_iff, Nat.ltb_lt, Nat.leb_le, !forallb_forall.
  intros [[[[Hused Hbudget] Hroot] Hbranches] Hleaves].
  destruct standalone; simpl in Hbudget; try lia.
  repeat split; auto.
  intros birth Hin. apply in_app_or in Hin as [Hin|Hin]; auto.
Qed.

(* An over-budget map cannot use the detached result. A failed birth
   check also leaves the guarded path responsible for any publication. *)
Definition usable_flush_walk standalone used owner root births :=
  (used <=? flush_walk_budget standalone) && owner && root && forallb (fun live => live) births.

Theorem wider_flush_rechecks_all_observations standalone used owner root births :
  6 < used -> usable_flush_walk standalone used owner root births = true ->
  standalone = true /\ used <= 8 /\ owner = true /\ root = true /\
  (forall birth, In birth births -> birth = true).
Proof.
  unfold usable_flush_walk. rewrite !andb_true_iff, Nat.leb_le, forallb_forall.
  intros Hused [[[Hbudget Howner] Hroot] Hbirths].
  destruct standalone; simpl in Hbudget; try lia. auto.
Qed.

(* Only a standalone FLUSH touching at most two bottom paths can spend
   more than eight descendant slots. The dirty leaf and publication bounds
   are separate and do not grow with this read allowance. *)
Definition two_path_flush_budget standalone paths :=
  if standalone && (paths <=? 2) then 10 else flush_walk_budget standalone.

Theorem deepest_standalone_flush_fits depth split :
  split <= depth -> depth <= 5 -> depth + split <= two_path_flush_budget true 2.
Proof. change (split <= depth -> depth <= 5 -> depth + split <= 10). lia. Qed.

Theorem wider_two_path_flush_requires_current_nodes standalone paths used owner root births :
  8 < used ->
  (used <=? two_path_flush_budget standalone paths) && owner && root &&
    forallb (fun live => live) births = true ->
  standalone = true /\ paths <= 2 /\ used <= 10 /\ owner = true /\ root = true /\
  (forall birth, In birth births -> birth = true).
Proof.
  rewrite !andb_true_iff, Nat.leb_le, forallb_forall.
  intros Hused [[[Hbudget Howner] Hroot] Hbirths].
  destruct standalone.
  - change (used <= if paths <=? 2 then 10 else 8) in Hbudget.
    destruct (paths <=? 2) eqn:E; [|lia].
    apply Nat.leb_le in E. repeat split; assumption || reflexivity.
  - change (used <= 4) in Hbudget. lia.
Qed.

(* One plan is either parked, admitted, or absent. A file owner may
   authorize a parked plan only against the exact selected graph. The
   identity abstracts the import, export, root and ordered member slots.
   Raw generation pins exclude reuse (LeasedRawRead.admitted_address_preserved).
   Failed acquisition of the pair does not leave a partial lease. *)
Module FileTurnRead.
Inductive slot := Empty | Parked (graph : nat) | Offered (graph : nat)
                        | Reading (graph : nat) (open : bool).
Definition offer s current eligible :=
  match s with
  | Parked graph => if eligible && Nat.eqb graph current then Offered graph else Empty
  | _ => s
  end.
Definition take s clean_match left right :=
  match s with
  | Offered graph => if clean_match && left && right then Reading graph true else Empty
  | _ => s
  end.
Definition close s := match s with Offered graph => Parked graph | Reading graph _ => Reading graph false | _ => s end.
Definition held s := match s with Reading _ _ => true | _ => false end.
Definition finish s fresh_path receipts whole :=
  match s with
  | Reading graph open =>
      match mirror_payload_result receipts true fresh_path true whole graph with
      | Some id => ((if open then Offered id else Parked id), Some id)
      | None => (Empty, None)
      end
  | _ => (s, None)
  end.

Theorem admitted_at_selected_graph old current eligible clean left right graph :
  take (offer (Parked old) current eligible) clean left right = Reading graph true ->
  old = current /\ graph = current /\ eligible = true /\ clean = true /\
  left = true /\ right = true.
Proof.
  unfold offer. destruct (eligible && (old =? current)) eqn:E; [|discriminate].
  apply andb_true_iff in E as [-> E]. apply Nat.eqb_eq in E. subst old.
  unfold take. destruct (clean && left && right) eqn:E; [|discriminate].
  rewrite !andb_true_iff in E. intros H. inversion H. tauto.
Qed.

Theorem close_preserves_only_existing_pins s clean left right :
  held (take (close s) clean left right) = held s /\
  take (close s) clean left right = close s.
Proof. destruct s; now split. Qed.

Theorem failed_pair_releases_both graph clean left right :
  left = false \/ right = false ->
  held (take (Offered graph) clean left right) = false.
Proof. destruct clean, left, right; simpl; intuition discriminate. Qed.

Theorem completion_unpins_and_requires_fresh_checks s path receipts whole :
  held (fst (finish s path receipts whole)) = false /\
  forall id, snd (finish s path receipts whole) = Some id ->
    (exists open, s = Reading id open) /\ path = true /\ receipts = true /\ whole = true.
Proof.
  destruct s as [|g|g|g open]; try destruct open; destruct path, receipts, whole;
    simpl; split; try reflexivity; intros id H; inversion H; eauto 6.
Qed.
Theorem only_same_turn_can_repeat graph :
  fst (finish (Reading graph true) true true true) = Offered graph /\
  fst (finish (close (Reading graph true)) true true true) = Parked graph.
Proof. now split. Qed.
(* A reader with the owner can perform offer, take and close before
   releasing the owner. Only physical protection survives that release. *)
Definition direct old current eligible clean left right :=
  close (take (offer (Parked old) current eligible) clean left right).

Theorem direct_pinned_only_after_recheck old current eligible clean left right :
  held (direct old current eligible clean left right) = true ->
  old = current /\ eligible = true /\ clean = true /\ left = true /\ right = true /\
  direct old current eligible clean left right = Reading current false.
Proof.
  unfold direct, offer. destruct (eligible && (old =? current)) eqn:E; [|discriminate].
  apply andb_true_iff in E as [-> E]. apply Nat.eqb_eq in E. subst old.
  unfold take. destruct (clean && left && right) eqn:E; [|discriminate].
  rewrite !andb_true_iff in E. simpl. tauto.
Qed.

Theorem direct_never_reoffers old current eligible clean left right path receipts whole :
  let s := direct old current eligible clean left right in
  take s true true true = s /\
  forall id, snd (finish s path receipts whole) = Some id ->
    fst (finish s path receipts whole) = Parked id.
Proof.
  unfold direct, offer. destruct (eligible && (old =? current));
    unfold take; destruct (clean && left && right), path, receipts, whole;
    simpl; split; try reflexivity; intros id H; inversion H; reflexivity.
Qed.
(* The owner may release or offer while the reader is still trying
   the mutex. Serialize registration and signalling with the plan slot.
   Do not recycle a signalled registration until its reader retires it. *)
Inductive waiter := Idle | Armed | Signalled.
Definition register w := match w with Idle => (Armed, true) | _ => (w, false) end.
Definition signal w := match w with Armed => Signalled | _ => w end.
Definition sleep w s :=
  match w, s with Armed, Parked _ => true | _, _ => false end.

Theorem signal_before_sleep w s :
  sleep (signal w) s = false /\ signal (signal w) = signal w /\
  (w <> Idle -> register (signal w) = (Signalled, false)).
Proof. destruct w; simpl; intuition congruence. Qed.

(* One opportunity to sleep. Even after an early or spurious wake, the
   reader needs a live matching offer. Otherwise it must take the owner. *)
Definition retry s clean left right :=
  match s with Offered _ => Some (take s clean left right) | _ => None end.
Theorem wake_needs_live_offer s clean left right g :
  retry (close s) clean left right = None /\
  (retry s clean left right = Some (Reading g true) ->
   s = Offered g /\ clean = true /\ left = true /\ right = true).
Proof.
  destruct s; split; try reflexivity; simpl; try discriminate.
  destruct (clean && left && right) eqn:E; [|discriminate].
  rewrite !andb_true_iff in E. intros H. inversion H. subst. tauto.
Qed.
End FileTurnRead.
Print Assumptions FileTurnRead.signal_before_sleep.
Print Assumptions FileTurnRead.wake_needs_live_offer.
Print Assumptions FileTurnRead.direct_pinned_only_after_recheck.
Print Assumptions FileTurnRead.direct_never_reoffers.
Print Assumptions FileTurnRead.admitted_at_selected_graph.
Print Assumptions FileTurnRead.close_preserves_only_existing_pins.
Print Assumptions FileTurnRead.failed_pair_releases_both.
Print Assumptions FileTurnRead.completion_unpins_and_requires_fresh_checks.
Print Assumptions FileTurnRead.only_same_turn_can_repeat.

Module PrivateCost.
(* One row per occupied edit, including a tombstone. A nonempty leaf
   retains its predecessor spans exactly once. Within and across leaves
   newly occupied blocks can precede cancelled ones. *)
Definition cost base rows := if rows =? 0 then 0 else base + rows * 4096.
Definition high := fold_right Nat.max 0.
Lemma covers rows peak : In rows peak -> rows <= high peak.
Proof. unfold high. induction peak; simpl; [tauto|]. intros [->|H]; [lia|].
  specialize (IHpeak H); lia. Qed.
Lemma leaf_prefix base rows counts : In rows counts -> cost base rows <= cost base (high counts).
Proof. intro H. pose proof (covers _ _ H). unfold cost.
  destruct (rows =? 0) eqn:E, (high counts =? 0) eqn:F; try lia.
  apply Nat.eqb_neq in E. apply Nat.eqb_eq in F. lia. Qed.
Theorem carry_peak prefix others base rows counts : In rows counts ->
  others + cost base rows <= Nat.max prefix (others + cost base (high counts)).
Proof. intro H. pose proof (leaf_prefix base rows counts H). lia. Qed.
Example mixed_replacement :
  cost 0 (high [1;2;1]) = 8192 /\ cost 0 1 = 4096.
Proof. split; reflexivity. Qed.
Print Assumptions carry_peak.
End PrivateCost.
