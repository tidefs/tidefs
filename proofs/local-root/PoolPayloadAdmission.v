(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
(* Free is allocator capacity before charging unpublished payload. Own is the
   old charge of exactly this handle. Others is the sum of all other charges.
   Metadata and media errors are not modeled; a reservation is not a barrier. *)
Definition replace (free others own next:nat) : option nat :=
  if (next <=? own) || (others + next <=? free) then Some (others + next) else None.
Lemma admitted_growth_fits free others own next sum :
  own < next -> replace free others own next = Some sum -> sum <= free.
Proof. unfold replace. intros H. rewrite (proj2 (Nat.leb_gt _ _) H). simpl.
  destruct (others + next <=? free) eqn:E; intros K; inversion K; subst.
  now apply Nat.leb_le. Qed.
Lemma release_works_even_under_pressure free others own next :
  next <= own -> replace free others own next = Some (others + next).
Proof. unfold replace. intro H. now rewrite (proj2 (Nat.leb_le _ _) H). Qed.
Lemma finish_leaves_siblings free others own : replace free others own 0 = Some others.
Proof. rewrite release_works_even_under_pressure by lia. now rewrite Nat.add_0_r. Qed.
Lemma charge_once free others own : replace free others own own = Some (others + own).
Proof. apply release_works_even_under_pressure. lia. Qed.
Lemma refuse_overcommit free others own next :
  own < next -> free < others + next -> replace free others own next = None.
Proof. unfold replace. intros H K. rewrite (proj2 (Nat.leb_gt _ _) H).
  now rewrite (proj2 (Nat.leb_gt _ _) K). Qed.
(* A barrier may consume at most its reserved physical append footprint.
   Under that premise the opposite order of two barriers is safe, too. *)
Lemma either_barrier_order free a b actual_a actual_b :
  a + b <= free -> actual_a <= a -> actual_b <= b ->
  b <= free - actual_a /\ a <= free - actual_b.
Proof. lia. Qed.
Lemma publication_bound n data maps roots actual_data actual_maps actual_roots :
  actual_data <= n * data -> actual_maps <= n * maps -> actual_roots <= roots ->
  actual_data + actual_maps + actual_roots <= n * (data + maps) + roots.
Proof. rewrite Nat.mul_add_distr_l. lia. Qed.

(* One old partial content chunk changes length across a sparse extension.
   If staged explicitly, its cost is already included among the dirty chunks.
   The implications below assume the Pool's cost bounds the actual append. *)
Definition file_tail_charge (other tail : nat) (dirty retained : bool) :=
  other + (if dirty || retained then tail else 0).
Lemma crossing_retained_tail_charges_once other tail :
  file_tail_charge other tail false true = file_tail_charge other tail true true.
Proof. reflexivity. Qed.
Lemma content_bound_with_retained_tail other tail actual_other actual_tail dirty retained :
  actual_other <= other -> actual_tail <= tail ->
  (dirty = false -> retained = false -> actual_tail = 0) ->
  actual_other + actual_tail <= file_tail_charge other tail dirty retained.
Proof. unfold file_tail_charge. destruct dirty, retained; simpl; intros; intuition lia. Qed.
(* Truncate prices the projected buffer before it drops the suffix. A
   half-open dirty segment covers the surviving chunk iff it still overlaps
   after clipping the segment itself to EOF. Empty intersections pay nothing. *)
Definition overlaps (a b lo hi : nat) := Nat.max a lo <? Nat.min b hi.
Lemma surviving_chunk_overlap start stop lo hi eof :
  overlaps start (Nat.min stop eof) lo hi =
  overlaps start stop lo (Nat.min hi eof).
Proof. unfold overlaps. now rewrite <- Nat.min_assoc, (Nat.min_comm eof hi), Nat.min_assoc. Qed.
Lemma discarded_suffix_leaves_tail_reserved other tail start stop lo hi eof :
  eof <= lo ->
  overlaps start (Nat.min stop eof) lo hi = false /\
  file_tail_charge other tail false true = other + tail.
Proof.
  intro H. split; [|reflexivity]. unfold overlaps. apply Nat.ltb_ge.
  eapply Nat.le_trans; [apply Nat.le_min_l|].
  eapply Nat.le_trans; [apply Nat.le_min_r|].
  eapply Nat.le_trans; [exact H|apply Nat.le_max_r].
Qed.

(* Spending one owner's reservation moves its cost into allocator occupancy;
   a sibling's admitted spend still fits, including either barrier ordering. *)
Lemma spend_leaves_other_credit free siblings own spent :
  siblings + own <= free -> spent <= own ->
  free - (siblings + own) = (free - spent) - (siblings + (own - spent)).
Proof. lia. Qed.

(* content_chunk_len in the file writer: absent chunks have length zero.
   When the file changes size, an old surviving untouched chunk needs copying
   only if this length changes. This is the index uncovered_tail checks;
   a sparse write never needs to scan all indices in the logical hole. *)
Definition chunk_len (grain size index : nat) := Nat.min grain (size - index * grain).
Lemma changed_surviving_chunk_at_eof grain small big index :
  0 < grain -> small <= big -> index * grain < small ->
  chunk_len grain small index <> chunk_len grain big index ->
  index = small / grain /\ small mod grain <> 0.
Proof.
  intros G S I D.
  assert (T : small < (index + 1) * grain).
  { destruct (lt_dec small ((index + 1) * grain)); auto.
    exfalso; apply D; unfold chunk_len.
    rewrite !Nat.min_l; nia. }
  assert (Q : index = small / grain).
  { apply Nat.div_unique with (r := small - index * grain); nia. }
  split; [exact Q|]. intro Z.
  pose proof (Nat.div_mod small grain ltac:(lia)). nia.
Qed.
Lemma aligned_eof_reuses_surviving_unchanged_chunks grain small big index :
  0 < grain -> small <= big -> index * grain < small -> small mod grain = 0 ->
  chunk_len grain small index = chunk_len grain big index.
Proof.
  intros G S I A. destruct (Nat.eq_dec (chunk_len grain small index)
    (chunk_len grain big index)); auto.
  destruct (changed_surviving_chunk_at_eof grain small big index G S I n) as [_ N]. contradiction.
Qed.

(* The placement receipt and record framing are fixed as one existing
   manifest grows. Its variable data cost is rounded to whole data stripes.
   Charging an entry's unrounded wire length is not always sufficient. *)
Definition stripes (k bytes : nat) := (bytes + (k - 1)) / k.
Lemma stripe_capacity_bounds_bytes k bytes : 0 < k -> bytes <= k * stripes k bytes.
Proof. intro K; unfold stripes.
  pose proof (Nat.div_mod (bytes + (k - 1)) k ltac:(lia)).
  pose proof (Nat.mod_upper_bound (bytes + (k - 1)) k ltac:(lia)). lia.
Qed.
Lemma stripes_fit k bytes q : 0 < k -> bytes <= k*q -> stripes k bytes <= q.
Proof. intros K B. unfold stripes. apply Nat.lt_succ_r.
  apply Nat.div_lt_upper_bound; nia.
Qed.
Theorem manifest_growth_stripe_bound k old growth : 0 < k ->
  k * stripes k (old + growth) <= k * stripes k old + k * stripes k growth.
Proof. intro K. rewrite <-Nat.mul_add_distr_l. apply Nat.mul_le_mono_l.
  apply stripes_fit; [exact K|]. rewrite Nat.mul_add_distr_l.
  pose proof (stripe_capacity_bounds_bytes k old K).
  pose proof (stripe_capacity_bounds_bytes k growth K). lia.
Qed.
Example manifest_wire_growth_can_undercharge :
  3 * stripes 3 172 > 3 * stripes 3 132 + 40.
Proof. vm_compute; lia. Qed.

(* The immutable graph prepared by a local volume may need less than its
   admission-time estimate. Checking the plan does not release the claim.
   The plan must bound all appends through canonical root publication. *)
Definition planned_flush (free siblings own plan : nat) : bool :=
  (plan <=? own) && (siblings + plan <=? free).

Lemma planned_flush_preserves_siblings free siblings own plan spent :
  planned_flush free siblings own plan = true -> spent <= plan ->
  spent <= own /\ siblings <= free - spent.
Proof. unfold planned_flush. rewrite Bool.andb_true_iff, !Nat.leb_le. lia. Qed.

Lemma planned_flush_refuses_short_or_unreserved free siblings own plan :
  own < plan \/ free < siblings + plan ->
  planned_flush free siblings own plan = false.
Proof. unfold planned_flush. rewrite Bool.andb_false_iff, !Nat.leb_gt. tauto. Qed.

Example slack_is_not_an_append :
  (2 + 9 <=? 10) = false /\ planned_flush 10 2 9 7 = true.
Proof. split; reflexivity. Qed.

(* prepare_volume_map visits each changed radix node once. At any level the
   number emitted is at most the dirty paths and at most the addressable
   nodes. Keep every other append bound, including both publication roots. *)
Lemma shared_radix_level_bound emitted paths nodes unit :
  emitted <= paths -> emitted <= nodes ->
  emitted * unit <= Nat.min paths nodes * unit <= paths * unit.
Proof. intros Hp Hn. split; apply Nat.mul_le_mono_r.
  - now apply Nat.min_glb.
  - apply Nat.le_min_l.
Qed.

(* The selected filesystem roots carry the sum of their unspent logical
   UNWRITTEN bytes. This is a lower bound, not a price for all future COW.
   A volume may grow its append claim only out of the remainder. Existing
   claims are not revoked by a new observation of filesystem space. *)
Definition volume_growth free promised siblings own next :=
  replace (free - promised) siblings own next.
Theorem volume_growth_leaves_selected_file_floor free promised siblings own next charged :
  own < next -> volume_growth free promised siblings own next = Some charged ->
  charged + promised <= free.
Proof.
  unfold volume_growth. intros G H.
  pose proof (admitted_growth_fits _ _ _ _ _ G H) as F.
  unfold replace in H. rewrite (proj2 (Nat.leb_gt _ _) G) in H; simpl in H.
  destruct (siblings + next <=? free - promised); inversion H; lia.
Qed.

(* The filesystem's selected root carries its unwritten byte count. The
   mutable accounting pages are refreshed later. An owner can stop between
   these steps on either an allocation or a release. *)
Record file_ledger := { selected : nat; side_count : nat }.
Inductive ledger_step := SelectFile (reserved : nat) | RefreshSide | MetadataOnly.
Definition apply_ledger (s : file_ledger) (step : ledger_step) : file_ledger :=
  match step with
  | SelectFile n => {| selected := n; side_count := side_count s |}
  | RefreshSide => {| selected := selected s; side_count := selected s |}
  | MetadataOnly => {| selected := selected s; side_count := side_count s |}
  end.
Fixpoint replay_ledger (s : file_ledger) (steps : list ledger_step) : file_ledger :=
  match steps with nil => s | cons a rest => replay_ledger (apply_ledger s a) rest end.
Fixpoint last_choice (n : nat) (steps : list ledger_step) : nat :=
  match steps with nil => n | cons a rest =>
    last_choice (match a with SelectFile m => m | _ => n end) rest end.
Lemma recover_reservation_at_any_cut s steps :
  selected (replay_ledger s steps) = last_choice (selected s) steps.
Proof. revert s. induction steps as [|a rest IH]; intro s; simpl; auto.
  rewrite IH. destruct a; reflexivity. Qed.

(* Before installing a hole, the active filesystem can use its projected
   subtotal: its new root selects both a prior release and the new range.
   A sibling's unpublished release cannot pay for an independent commit.
   Its unpublished increase is already owed, even if its root is older. *)
Definition parked_floor (entries : list (nat * nat)) :=
  fold_right (fun p n => Nat.max (fst p) (snd p) + n) 0 entries.
Lemma parked_selection_covered entries : forall chosen,
  Forall2 (fun p n => n = fst p \/ n = snd p) entries chosen ->
  fold_right Nat.add 0 chosen <= parked_floor entries.
Proof. intros chosen H. induction H as [|[a b] v l r Hchoice Hrest IH]; simpl; auto.
  destruct Hchoice; simpl in *; lia. Qed.
Lemma range_admission_covers_selected_or_live free dirty detached entries chosen live holes :
  Forall2 (fun p n => n = fst p \/ n = snd p) entries chosen ->
  dirty + detached + parked_floor entries + live + holes <= free ->
  dirty + detached + fold_right Nat.add 0 chosen + live + holes <= free.
Proof. intros H F. pose proof (parked_selection_covered _ _ H); lia. Qed.
Lemma add_unselected_growth old live :
  old + (live - old) = Nat.max old live.
Proof. lia. Qed.

(* A capacity observer owns no file grant. Include the selected sum for
   detached filesystems; any dirty filesystem could retain its old grant or
   publish its new one. An unpublished release is not generally free space. *)
Definition unreserved_bytes free pending detached entries :=
  free - (pending + detached + parked_floor entries).
Theorem observer_excludes_each_possible_grant free pending detached entries chosen :
  Forall2 (fun p n => n = fst p \/ n = snd p) entries chosen ->
  unreserved_bytes free pending detached entries <=
    free - (pending + detached + fold_right Nat.add 0 chosen).
Proof. intro H. unfold unreserved_bytes.
  pose proof (parked_selection_covered entries chosen H). lia. Qed.

(* A growing file claim can only draw from its own filesystem. A detached
   peer stays selected; each parked peer could recover or publish its live
   projection. This is a lower bound, not a proof of future media placement. *)
Theorem file_growth_excludes_peer_grants free pending own next detached entries chosen total :
  own < next ->
  Forall2 (fun p n => n = fst p \/ n = snd p) entries chosen ->
  replace free (pending + detached + parked_floor entries) own next = Some total ->
  next + pending + detached + fold_right Nat.add 0 chosen <= free.
Proof. intros G H R. pose proof (parked_selection_covered entries chosen H).
  unfold replace in R. rewrite (proj2 (Nat.leb_gt _ _) G) in R. simpl in R.
  destruct (_ <=? free) eqn:F; try discriminate. apply Nat.leb_le in F. lia. Qed.

(* The live filesystem subtotal is atomic with this writer's mutation.  A
   fully unwritten request can stage using its containing unwritten extent;
   a mixed request discounts only the bytes it actually converts.  Both
   witnesses belong to the same inode.  Neither authorizes a sibling's bytes. *)
Definition file_range_credit (converted suffix : nat) := Nat.max converted suffix.
Lemma file_range_preserves_other_inodes foreign own converted suffix :
  converted <= own -> suffix <= own ->
  foreign <= foreign + own - file_range_credit converted suffix.
Proof. unfold file_range_credit; lia. Qed.
Lemma ordinary_growth_has_no_file_credit : file_range_credit 0 0 = 0.
Proof. reflexivity. Qed.
Theorem range_claim_preserves_file_grants free pending prior next peers foreign own converted suffix total :
  prior < next -> converted <= own -> suffix <= own ->
  replace free (pending + peers + (foreign + own - file_range_credit converted suffix)) prior next = Some total ->
  next + pending + peers + foreign <= free.
Proof. intros G C S R. pose proof (file_range_preserves_other_inodes foreign own converted suffix C S).
  unfold replace in R. rewrite (proj2 (Nat.leb_gt _ _) G) in R. simpl in R.
  destruct (_ <=? free) eqn:F; try discriminate. apply Nat.leb_le in F. lia. Qed.

(* Price the ranges left after authenticating the writer's own extent. The
   unit is one filesystem accounting block with its Pool frame and receipts;
   a final short block uses its own frame. This does not model filesystem
   commit metadata, checkpoint placement, or bounds for repeated fsync. *)
Definition file_append_floor (blocks framed_block framed_tail : nat) :=
  blocks * framed_block + framed_tail.
Lemma file_append_floor_covers_grant blocks block tail framed_block framed_tail :
  block <= framed_block -> tail <= framed_tail ->
  blocks * block + tail <= file_append_floor blocks framed_block framed_tail.
Proof. unfold file_append_floor; nia. Qed.
Lemma framed_competitor_admission free pending prior next blocks full tail total :
  prior < next ->
  replace free (pending + file_append_floor blocks full tail) prior next = Some total ->
  next + pending + blocks * full + tail <= free.
Proof. intros G R. unfold replace, file_append_floor in R.
  rewrite (proj2 (Nat.leb_gt _ _) G) in R. simpl in R.
  destruct (_ <=? free) eqn:F; try discriminate. apply Nat.leb_le in F. lia. Qed.

Module GrantShape.

(* One row per distinct fixed-size copy-on-write grain. n counts units
   still owed, each independently writable. A private grain returns its
   old slot after selection, never before. All slots are interchangeable. *)
Inductive grain := Fresh (n : nat) | Private (n : nat).
Definition first g := match g with Fresh (S _) => 1 | _ => 0 end.
Definition again g :=
  match g with Fresh (S (S _)) | Private (S _) => 1 | _ => 0 end.
Fixpoint count (f : grain -> nat) rows :=
  match rows with nil => 0 | g :: rest => f g + count f rest end.

(* Stage at most one replacement per grain. a slots stay occupied and
   b slots turn over before the next batch. *)
Inductive stage : list grain -> list grain -> nat -> nat -> Prop :=
| idle rows : stage rows rows 0 0
| skip g xs ys a b : stage xs ys a b -> stage (g :: xs) (g :: ys) a b
| fill n k xs ys a b : k < n -> stage xs ys a b ->
    stage (Fresh n :: xs) (Private k :: ys) (S a) b
| rewrite_private n k xs ys a b : k < n -> stage xs ys a b ->
    stage (Private n :: xs) (Private k :: ys) a (S b).

Lemma accounting xs ys a b : stage xs ys a b ->
  count first xs = a + count first ys /\ b <= count again xs /\
  count again ys <= count again xs.
Proof.
  induction 1; cbn [count]; try lia;
    destruct n as [|[|n]], k; cbn [first again]; lia.
Qed.

Definition bill width rows := count first rows + Nat.min width (count again rows).

(* Observe staged slots now or continue after settlement, charging only
   the net growth from earlier batches. *)
Inductive peak (width : nat) : list grain -> nat -> Prop :=
| now xs ys a b : stage xs ys a b -> a + b <= width -> peak width xs (a + b)
| later xs ys a b p : stage xs ys a b -> a + b <= width ->
    peak width ys p -> peak width xs (a + p).

Lemma covered width xs p : peak width xs p -> p <= bill width xs.
Proof.
  unfold bill. induction 1; pose proof (accounting _ _ _ _ H); lia.
Qed.

(* A legal order that attains the bill: touch every fresh grain once,
   leaving all possible rewrites available, then fill one rewrite batch. *)
Lemma touch xs : 0 < count first xs ->
  exists ys, stage xs ys 1 0 /\ count again ys = count again xs.
Proof.
  induction xs as [|g xs IH]; cbn [count]; [lia|].
  destruct (first g) as [|v] eqn:E; intro H.
  - destruct (IH ltac:(lia)) as (ys & B & A).
    exists (g :: ys). split; [now apply skip|cbn [count]; lia].
  - destruct g as [[|n]|n]; cbn [first] in E; try discriminate.
    exists (Private n :: xs). split; [apply fill; [lia|constructor]|].
    destruct n; reflexivity.
Qed.

Lemma together xs q : count first xs = 0 -> q <= count again xs ->
  exists ys, stage xs ys 0 q.
Proof.
  revert q. induction xs as [|g xs IH]; intros [|q] F Q;
    try (eexists; apply idle); cbn [count] in *; try lia.
  destruct (again g) as [|v] eqn:E.
  - destruct (IH (S q) ltac:(lia) ltac:(lia)) as [ys B].
    exists (g :: ys). now apply skip.
  - destruct g as [[|n]|[|n]]; cbn [first again] in *; try lia.
    destruct (IH q ltac:(lia) ltac:(lia)) as [ys B].
    exists (Private 0 :: ys). apply rewrite_private; [lia|exact B].
Qed.

Theorem exact_peak width xs : 0 < width ->
  peak width xs (bill width xs) /\ (forall p, peak width xs p -> p <= bill width xs).
Proof.
  intro W. split; [|exact (covered width xs)].
  unfold bill. remember (count first xs) as n eqn:E. revert xs E.
  induction n; intros xs E.
  - destruct (together xs (Nat.min width (count again xs)) ltac:(lia) ltac:(lia)) as [ys B].
    eapply now; [exact B|lia].
  - destruct (touch xs ltac:(lia)) as (ys & B & A).
    pose proof (accounting _ _ _ _ B). rewrite <- A.
    change (peak width xs (1 + (n + Nat.min width (count again ys)))).
    eapply later; [exact B|lia|apply IHn; lia].
Qed.

Corollary safe_width width xs free : 0 < width ->
  ((forall p, peak width xs p -> p <= free) <->
   count first xs + count again xs <= free \/ count first xs + width <= free).
Proof.
  intro W. destruct (exact_peak width xs W) as [P B]. split.
  - intro H. specialize (H _ P). unfold bill in H. lia.
  - intros H p Hp. specialize (B _ Hp). unfold bill in B. lia.
Qed.

Example same_bytes :
  bill 1 (Fresh 4 :: nil) = 2 /\
  bill 1 (Fresh 1 :: Fresh 1 :: Fresh 1 :: Fresh 1 :: nil) = 4.
Proof. split; reflexivity. Qed.

Print Assumptions exact_peak.
Print Assumptions safe_width.
End GrantShape.

(* FUSE pressure is advisory. Admission uses a single governor snapshot,
   refreshed after inode notifications. Every category contributes to
   the global maximum: 0 is clear, 1 soft, 2 hard. *)
Definition global_pressure (levels : list nat) := fold_right Nat.max 0 levels.

Lemma global_includes_request_category levels category :
  In category levels -> Nat.max category (global_pressure levels) = global_pressure levels.
Proof.
  intro Present. apply Nat.max_r. unfold global_pressure.
  induction levels as [|a rest IH]; simpl in *; [contradiction|].
  destruct Present as [E|InRest]; [subst; apply Nat.le_max_l|].
  eapply Nat.le_trans; [apply IH; exact InRest|apply Nat.le_max_r].
Qed.

Definition pressure_for_admission inode (before after : list nat) :=
  global_pressure (if inode =? 0 then before else after).

Theorem admission_uses_current_pressure inode before after category :
  In category (if inode =? 0 then before else after) ->
  pressure_for_admission inode before after =
  Nat.max category (pressure_for_admission inode before after).
Proof. intro Present. symmetry. now apply global_includes_request_category. Qed.

Example cleared_pressure_does_not_defer :
  pressure_for_admission 1 (1 :: 0 :: nil) (0 :: 0 :: nil) = 0.
Proof. reflexivity. Qed.
Print Assumptions admission_uses_current_pressure.

Module DirtyWindow.
(* A writer owns just its contribution, including any older cut still
   using its account. Grow before funding the disk claim. Do not spend a
   reduction while the old image is still visible outside the owner lock. *)
Definition acquire limit peers old next := replace limit peers old (Nat.max old next).
Theorem covers_both limit peers old next held :
  peers + old <= limit -> acquire limit peers old next = Some held ->
  held <= limit /\ peers + old <= held /\ peers + next <= held.
Proof.
  unfold acquire, replace. intros Bound.
  destruct ((Nat.max old next <=? old) || (peers + Nat.max old next <=? limit)) eqn:E;
    intros H; inversion H; subst. apply Bool.orb_true_iff in E.
  destruct E as [E|E]; apply Nat.leb_le in E; lia.
Qed.
Theorem refuse_before_funding limit peers old next :
  peers + old <= limit -> limit < peers + next -> acquire limit peers old next = None.
Proof. unfold acquire. intros. apply refuse_overcommit; lia. Qed.
(* Siblings may have changed their debits during the detached copy.
   Completion shrinks only the calling writer. Refusal keeps its old
   debit. Neither may restore an old snapshot of the Pool total. *)
Theorem settle limit live_peers old next (accepted : bool) :
  replace limit live_peers (Nat.max old next) (if accepted then next else old) =
  Some (live_peers + (if accepted then next else old)).
Proof. apply release_works_even_under_pressure. destruct accepted; lia. Qed.
Theorem cut_returns_only_its_permits limit peers sealed younger :
  replace limit peers (sealed + younger) younger = Some (peers + younger).
Proof. apply release_works_even_under_pressure. lia. Qed.
Theorem competing_writer limit peers a b x y held :
  peers + b + a <= limit -> acquire limit (peers + b) a x = Some held ->
  limit < peers + Nat.max a x + y -> acquire limit (peers + Nat.max a x) b y = None.
Proof. intros B A L. pose proof (covers_both _ _ _ _ _ B A).
  apply refuse_before_funding; lia. Qed.
Print Assumptions covers_both.
Print Assumptions settle.
Print Assumptions cut_returns_only_its_permits.
Print Assumptions competing_writer.
End DirtyWindow.

Module DirtyPressure.
(* A substantial holder can settle an existing group early. Near the
   hard limit even small exports participate. This is scheduling, not
   authorization, and it never clears a saved failure. *)
Definition due limit margin total own :=
  (0 <? own) && (limit - limit / 4 <=? total) &&
  ((limit / 4 <=? own) || (limit - total <=? margin)).
Lemma full_needs_service limit margin own :
  0 < own -> due limit margin limit own = true.
Proof. intro H. unfold due. apply Bool.andb_true_iff. split.
  - apply Bool.andb_true_iff. split; [apply Nat.ltb_lt|apply Nat.leb_le]; lia.
  - apply Bool.orb_true_iff. right. apply Nat.leb_le. lia.
Qed.
Lemma no_clean_flush limit margin total : due limit margin total 0 = false.
Proof. reflexivity. Qed.
Lemma small_busy_writer limit margin total own :
  own < limit / 4 -> margin < limit - total -> due limit margin total own = false.
Proof. intros A B. unfold due. rewrite (proj2 (Nat.leb_gt _ _) A), (proj2 (Nat.leb_gt _ _) B).
  apply Bool.andb_false_r. Qed.
Print Assumptions full_needs_service.
Print Assumptions small_busy_writer.
End DirtyPressure.
