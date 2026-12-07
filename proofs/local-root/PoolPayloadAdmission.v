(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.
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
