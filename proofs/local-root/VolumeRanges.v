(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lists.List Lia.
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
