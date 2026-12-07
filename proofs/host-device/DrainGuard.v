(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Bool Lia.
Local Open Scope N_scope.
(* Work in distances from a start, so an exclusive end never needs to fit
   in a machine word. Zero-length ranges have no member. *)
Definition contains_block start len block := start<=block<start+len.
Definition intersection {V B} (choose:B->B->B->B) (le lt:V->V->B)
 (sub:V->V->V) (both:B->B->B) (nonempty:V->B) (a n b m:V) := choose (le a b)
 (both (nonempty m) (lt (sub b a) n)) (both (nonempty n) (lt (sub a b) m)).
Definition overlaps := intersection (fun x y z:bool=>if x then y else z)
 N.leb N.ltb N.sub andb (N.ltb 0).
Theorem common_block a n b m : overlaps a n b m=true <->
 exists block,contains_block a n block /\ contains_block b m block.
Proof. unfold overlaps,intersection,contains_block. destruct (N.leb_spec a b);
 rewrite andb_true_iff,!N.ltb_lt;split;[intros;exists b|intros [? [? ?]]|intros;exists a|intros [? [? ?]]];lia. Qed.
Theorem adjacent a n m : overlaps a n (a+n) m=false.
Proof. apply Bool.not_true_is_false. rewrite common_block. unfold contains_block. intros [? [? ?]];lia. Qed.
(* In either branch the machine subtracts the smaller start from the larger;
   the distance is representable without forming a past-the-end address. *)
Lemma distance_fits limit a b : a<=limit -> b<=limit ->
 (a<=b -> a+(b-a)=b /\ b-a<=limit) /\ (b<a -> b+(a-b)=a /\ a-b<=limit).
Proof. lia. Qed.
Inductive guard := Open | Blocked | Resolved.
Definition pending g := match g with Resolved=>false|_=>true end.
Definition refresh g (dirty:bool) := if pending g then if dirty then Blocked else Open else Resolved.
Definition blocks g a n b m := pending g && overlaps a n b m.
Theorem drain_exact g a n b m : blocks g a n b m=true <-> g<>Resolved /\
 exists block,contains_block a n block /\ contains_block b m block.
Proof. unfold blocks;rewrite andb_true_iff,common_block. destruct g;simpl;intuition congruence. Qed.
Theorem resolved_is_terminal dirty : refresh Resolved dirty=Resolved.
Proof. reflexivity. Qed.

(* Image writes live separately from the fence's queue. A shrink may not
   remove a block from a pending image write. Keep completed rows as history. *)
From Stdlib Require Import List.
Record image_epoch := Epoch { start : N; block_count : N; sealed : bool; retired : bool }.
Definition dirty_meets {B} (both:B->B->B) (neg:B->B) (s r shared:B) :=
 both (neg s) (both (neg r) shared).
Definition scan_tail {V B L} (lt:V->V->B) (sub:V->V->V) (both:B->B->B)
 (any_dirty:L->V->V->B) (old next:V) (rows:L) :=
 both (lt next old) (any_dirty rows next (sub old next)).
Definition needs_drain := scan_tail N.ltb N.sub andb (fun rows next count =>
 existsb (fun row => dirty_meets andb negb (sealed row) (retired row)
   (overlaps (start row) (block_count row) next count)) rows).
Theorem needs_drain_exact old next rows : needs_drain old next rows=true <->
 exists row x, In row rows /\ sealed row=false /\ retired row=false /\
 contains_block (start row) (block_count row) x /\ next<=x<old.
Proof.
 unfold needs_drain,scan_tail;rewrite andb_true_iff,N.ltb_lt,existsb_exists.
 split.
 - intros [H [row [Hin D]]]. unfold dirty_meets in D.
   rewrite !andb_true_iff,!negb_true_iff,common_block in D.
   destruct D as [S [R [x [C T]]]]. unfold contains_block in T.
   exists row,x;repeat split;try assumption;unfold contains_block in *;lia.
 - intros [row [x [Hin [S [R [C T]]]]]]. split;[lia|exists row;split;[exact Hin|]].
   unfold dirty_meets;rewrite S,R;cbn. apply common_block;exists x;split;[exact C|].
   unfold contains_block;lia.
Qed.
Theorem draining_all_unblocks old next rows :
 (forall row, In row rows -> sealed row=true \/ retired row=true) -> needs_drain old next rows=false.
Proof. intros H. apply Bool.not_true_is_false. rewrite needs_drain_exact.
 intros [row [x [Hin [S [R _]]]]]. destruct (H row Hin);congruence. Qed.

(* A partial replacement can leave a newly recorded fragment in the removed
   tail. It blocks shrink independently of the already-retired original. *)
Corollary surviving_tail_blocks old next rows a n x : In (Epoch a n false false) rows ->
 contains_block a n x -> next<=x<old -> needs_drain old next rows=true.
Proof. intros H C T;apply needs_drain_exact;exists (Epoch a n false false),x;auto. Qed.
