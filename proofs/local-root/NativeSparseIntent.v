(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import List Arith Bool Lia.
Import ListNotations.

(* Fixed admitted radix height. A dirty ordinal denotes a canonical nonzero
   final payload. The current slice can introduce a row or subtree, but does
   not remove an existing row or grow the height. Existing framing, replay
   and exact-root selection are outside this model. *)
Section Rewrite.
Context {Ref : Type}.
Variables (old dirty : nat -> option Ref).
Definition rewrite q := match dirty q with Some p => Some p | None => old q end.
Definition payload (decode : Ref -> nat) (p : option Ref) :=
  match p with Some r => decode r | None => 0 end.

Theorem patched_children_select_the_exact_ordinal q :
  rewrite q = (match dirty q with None => old q | Some r => Some r end).
Proof. reflexivity. Qed.

Theorem a_hole_reads_as_zero_until_written decode q :
  old q = None ->
  payload decode (rewrite q) = payload decode (dirty q).
Proof. intros H. unfold rewrite. now destruct (dirty q); rewrite ?H. Qed.

Theorem an_untouched_row_keeps_its_exact_reference q :
  dirty q = None -> rewrite q = old q.
Proof. intro H. unfold rewrite. now rewrite H. Qed.

Theorem patch_does_not_remove_existing_rows q :
  old q <> None -> rewrite q <> None.
Proof. unfold rewrite. now destruct (dirty q); [discriminate|]. Qed.

Variable contains : nat -> nat -> Prop.
Definition needed (refs : nat -> option Ref) page :=
  exists q, contains page q /\ refs q <> None.
Theorem rewritten_page_has_old_or_new_occupancy page :
  needed rewrite page <-> needed old page \/ needed dirty page.
Proof.
  unfold needed. split.
  - intros (q & H & R). unfold rewrite in R. destruct (dirty q) eqn:D.
    + right. exists q. split; [exact H|congruence].
    + left. now exists q.
  - intros [(q & H & O)|(q & H & D)].
    + exists q. split; [exact H|now apply patch_does_not_remove_existing_rows].
    + exists q. split; [exact H|]. unfold rewrite. destruct (dirty q); congruence.
Qed.
End Rewrite.

(* Old placements are carried, never restaged. Each path is represented once.
   Batches charge every distinct possible edited row/page before a receipt;
   a no-op on a hole may consume no staged row/page, never an extra one. *)
Definition frames (data pages : list nat) := 3 + length data + length pages.
Definition reserve bytes slots data pages := frames data pages <=? Nat.min bytes slots.
Theorem every_actual_subset_fits_the_grant bytes slots data pages keep_data keep_page :
  reserve bytes slots data pages = true ->
  frames (filter keep_data data) (filter keep_page pages) <= bytes /\
  frames (filter keep_data data) (filter keep_page pages) <= slots.
Proof.
  unfold reserve, frames. intros H; apply Nat.leb_le in H.
  apply Nat.min_glb_iff in H as [B S].
  assert (bound : forall (keep : nat -> bool) rows, length (filter keep rows) <= length rows).
  { intros keep rows; induction rows; simpl; [lia|]. destruct (keep a); simpl; lia. }
  pose proof (bound keep_data data). pose proof (bound keep_page pages). lia.
Qed.

Print Assumptions rewritten_page_has_old_or_new_occupancy.
Print Assumptions patch_does_not_remove_existing_rows.
Print Assumptions every_actual_subset_fits_the_grant.
