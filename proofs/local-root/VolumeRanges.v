(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lists.List Sorting.Permutation Lia.
Import ListNotations.

(* The flat meaning of one radix leaf. Physical addresses and receipts are
   Pool-owned. This model names exact immutable objects and positions within
   them; None is a hole, not a read from an arbitrary previous generation. *)
Record location := { object : nat; block : nat }.
Definition image := nat -> option location.
Definition covers start len i := (start <=? i) && (i <? start + len).
Definition paint (old : image) start len (new : nat -> option location) : image :=
  fun i => if covers start len i then new (i - start) else old i.
Definition write old start len name :=
  paint old start len (fun offset => Some {| object := name; block := offset |}).
Definition zero old start len := paint old start len (fun _ => None).

Theorem untouched old start len new i :
  i < start \/ start + len <= i -> paint old start len new i = old i.
Proof.
  intros [H|H]; unfold paint, covers.
  - apply Nat.leb_gt in H. rewrite H. reflexivity.
  - apply Nat.ltb_ge in H. rewrite H, andb_false_r. reflexivity.
Qed.
Theorem inside old start len new i :
  start <= i < start + len -> paint old start len new i = new (i - start).
Proof. intros [A B]. apply Nat.leb_le in A. apply Nat.ltb_lt in B.
  unfold paint, covers. now rewrite A, B. Qed.
Theorem shrunk_is_hole_after_regrowth old keep limit i :
  keep <= i < limit -> zero old keep (limit - keep) i = None.
Proof. intros H. apply inside. lia. Qed.

(* A dense legacy leaf can be carried by a single exact span. Slicing keeps
   the same backing identity and advances its original object offset. *)
Record span := { first : nat; count : nat; owner : nat; offset : nat }.
Definition loc (s : span) i :=
  if covers (first s) (count s) i then
    Some {| object := owner s; block := offset s + (i - first s) |}
  else None.
Definition slice s start len :=
  {| first := start; count := len; owner := owner s;
     offset := offset s + (start - first s) |}.
Theorem slice_exact s start len i :
  first s <= start -> start + len <= first s + count s ->
  start <= i < start + len -> loc (slice s start len) i = loc s i.
Proof.
  intros A B [C D]. assert ((start <=? i) = true) by now apply Nat.leb_le.
  assert ((i <? start + len) = true) by now apply Nat.ltb_lt.
  assert ((first s <=? i) = true) by (apply Nat.leb_le; lia).
  assert ((i <? first s + count s) = true) by (apply Nat.ltb_lt; lia).
  unfold loc. change ((if covers start len i then Some {| object := owner s; block := offset s + (start - first s) + (i - start) |} else None) = (if covers (first s) (count s) i then Some {| object := owner s; block := offset s + (i - first s) |} else None)).
  unfold covers. rewrite H, H0, H1, H2. cbn.
  f_equal. f_equal. lia.
Qed.

(* Reader authenticates the referenced whole object. Reachability keeps its
   lifetime even when only a slice remains. No replay overlay or parent chain. *)
Definition names (m : image) key := exists i b, m i = Some {| object := key; block := b |}.
Theorem retained_slice_names_original old start len new i b key :
  (i < start \/ start + len <= i) -> old i = Some {| object := key; block := b |} ->
  names (paint old start len new) key.
Proof. intros H E. exists i, b. rewrite untouched; assumption. Qed.

(* Nonzero edits are packed in rank order, independent of their logical
   gaps. At publication, a span ends before it would cross to the next
   object. A reservation counts each full object and the optional tail. *)
Section BoundedPayload.
Variable width total : nat.
Hypothesis nonzero_width : 0 < width.
Definition part rank := rank / width.
Definition part_offset rank := rank mod width.
Definition part_len index := Nat.min width (total - index * width).
Definition part_count := total / width + (if total mod width =? 0 then 0 else 1).

Theorem bounded_payload_rank rank : rank < total ->
  rank = part rank * width + part_offset rank /\
  part rank < part_count /\ part_offset rank < part_len (part rank).
Proof.
  intros R. unfold part, part_offset, part_len, part_count.
  pose proof (Nat.div_mod rank width ltac:(lia)) as D.
  pose proof (Nat.div_mod total width ltac:(lia)) as T.
  pose proof (Nat.mod_upper_bound rank width ltac:(lia)) as M.
  pose proof (Nat.mod_upper_bound total width ltac:(lia)) as MT.
  split; [nia|]. split.
  - destruct (total mod width =? 0) eqn:E.
    + apply Nat.eqb_eq in E; nia.
    + nia.
  - apply Nat.min_glb_lt; nia.
Qed.

Theorem reserved_payload_blocks :
  total = (total / width) * width + total mod width.
Proof. pose proof (Nat.div_mod total width ltac:(lia)); nia. Qed.
End BoundedPayload.

(* One validated leaf has disjoint spans. A range read may reorder its
   overlapping spans by full immutable reference (not just physical offset).
   This model assumes authentication returns one immutable image per identity. *)
Definition uniquely_mapped (spans : list span) :=
  forall s t i a b, In s spans -> In t spans ->
    loc s i = Some a -> loc t i = Some b -> a = b.

Fixpoint resolve spans i :=
  match spans with
  | [] => None
  | s :: rest => match loc s i with Some l => Some l | None => resolve rest i end
  end.

Lemma resolve_some spans i l :
  resolve spans i = Some l -> exists s, In s spans /\ loc s i = Some l.
Proof.
  induction spans as [|s rest IH]; simpl; [discriminate|].
  destruct (loc s i) as [a|] eqn:E.
  - intros H; inversion H; subst. exists s; auto.
  - intros H. apply IH in H as [t [B C]]. exists t; auto.
Qed.

Lemma resolve_none spans i :
  resolve spans i = None -> forall s, In s spans -> loc s i = None.
Proof.
  induction spans as [|s rest IH]; simpl.
  - contradiction.
  - destruct (loc s i) eqn:E; [discriminate|].
    intros H t [<- | B]; auto.
Qed.

Theorem grouped_span_permutation_preserves_mapping before after i :
  uniquely_mapped before -> Permutation before after ->
  resolve before i = resolve after i.
Proof.
  intros U P. destruct (resolve before i) eqn:B, (resolve after i) eqn:A; auto.
  - destruct (resolve_some _ _ _ B) as [s [Hs Ls]].
    destruct (resolve_some _ _ _ A) as [t [Ht Lt]].
    assert (Ht' : In t before) by (eapply Permutation_in; [apply Permutation_sym; exact P | exact Ht]).
    f_equal. exact (U s t i _ _ Hs Ht' Ls Lt).
  - destruct (resolve_some _ _ _ B) as [s [Hs Ls]].
    rewrite (resolve_none _ _ A s (Permutation_in _ P Hs)) in Ls. discriminate.
  - destruct (resolve_some _ _ _ A) as [t [Ht Lt]].
    rewrite (resolve_none _ _ B t (Permutation_in _ (Permutation_sym P) Ht)) in Lt. discriminate.
Qed.

Definition loads_for_spans spans := nodup Nat.eq_dec (map owner spans).
Theorem all_references_loaded_once spans :
  NoDup (loads_for_spans spans) /\
  (forall ref, In ref (loads_for_spans spans) <-> exists s, In s spans /\ owner s = ref).
Proof.
  unfold loads_for_spans. split; [apply NoDup_nodup|].
  intros ref. rewrite nodup_In, in_map_iff. split.
  - intros [s [E H]]. exists s. auto.
  - intros [s [H E]]. exists s. auto.
Qed.

Print Assumptions grouped_span_permutation_preserves_mapping.
Print Assumptions all_references_loaded_once.

(* The decoder validates the header and checksum before scanning rows.
   row_ok abstracts the local range and payload-offset checks. The scan
   must still reject an invalid suffix, even after finding the block. *)
Section CheckedPoint.
Variable row_ok : span -> bool.
Definition row_valid after s := (after <=? first s) && row_ok s.
Definition next_row s := first s + count s.

Fixpoint valid_rows after rows :=
  match rows with
  | [] => true
  | s :: rest => row_valid after s && valid_rows (next_row s) rest
  end.

Fixpoint checked_point after i rows (found : option location) :=
  match rows with
  | [] => Some found
  | s :: rest =>
      if row_valid after s then
        let next := match found with Some _ => found | None => loc s i end in
        checked_point (next_row s) i rest next
      else None
  end.

Theorem checked_point_preserves_full_leaf after i rows found :
  checked_point after i rows found =
  if valid_rows after rows then
    Some (match found with Some _ => found | None => resolve rows i end)
  else None.
Proof.
  revert after found. induction rows as [|s rest IH]; intros after found; simpl.
  - now destruct found.
  - destruct (row_valid after s); [|reflexivity]. rewrite IH.
    destruct (valid_rows (next_row s) rest), found, (loc s i); reflexivity.
Qed.
End CheckedPoint.
Print Assumptions checked_point_preserves_full_leaf.

(* The export uses the final completely traversed map. Only an absent
   extent is a hole; a failed check of a named whole object fails admission. *)
Section SparseExport.
Variable verified : nat -> nat -> option nat.
Definition export_read (m : image) (i : nat) : option nat :=
  match m i with
  | None => Some 0
  | Some l => verified (object l) (block l)
  end.

Theorem native_absent_extent_is_zero m i :
  m i = None -> export_read m i = Some 0.
Proof. unfold export_read; now intros ->. Qed.

Theorem native_unverified_extent_is_not_a_hole m i l :
  m i = Some l -> verified (object l) (block l) = None ->
  export_read m i = None.
Proof. unfold export_read; now intros ->. Qed.
End SparseExport.

Print Assumptions native_absent_extent_is_zero.
Print Assumptions native_unverified_extent_is_not_a_hole.

(* The raw append inventory applies only a fully verified removal. An
   older PUT is not visible after its checked tombstone, and an unverified
   tombstone does not erase the live handoff. *)
Definition deletion_handoff_live (latest_first : list (option bool)) :=
  hd true (fold_right (fun v rows => match v with
    | Some live => live :: rows | None => rows end) [] latest_first).

Theorem native_checked_removal_clears_handoff prior :
  deletion_handoff_live (Some false :: prior) = false.
Proof. reflexivity. Qed.

Theorem native_unchecked_removal_keeps_handoff prior :
  deletion_handoff_live (None :: Some true :: prior) = true.
Proof. reflexivity. Qed.

Print Assumptions native_checked_removal_clears_handoff.
Print Assumptions native_unchecked_removal_keeps_handoff.
