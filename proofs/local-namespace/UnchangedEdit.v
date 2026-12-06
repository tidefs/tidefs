(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat NArith.NArith Bool.Bool Lia.
Require SparseSeek EditExtent.
(* A punch edits iff an allocated byte is in the clipped half-open range.
   In particular a data run starting exactly at the clipped end is not hit. *)
Definition hit_with {A B P} (both:B->B->B) (lt:A->A->B) (within:P->A->B)
 (off stop:A) (first:P) := both (lt off stop) (within first stop).
Definition hit off stop rs := hit_with andb Nat.ltb
 (fun p e=>match p with None=>false | Some q=>q<?e end) off stop (SparseSeek.seek true off rs).
Theorem hit_exact off stop rs : hit off stop rs=true <->
 exists q,off<=q<stop /\ SparseSeek.covers true 0 rs q.
Proof. unfold hit,hit_with. pose proof (SparseSeek.seek_is_first true off rs) as S.
 destruct (SparseSeek.seek true off rs) as [p|];unfold SparseSeek.answer,SparseSeek.least,SparseSeek.eligible in S.
 - destruct S as ([I [O [C|[F _]]]]&M);try discriminate. rewrite Bool.andb_true_iff, !Nat.ltb_lt.
   split;[intros [_ L];exists p;auto|intros [q [[L R] K]];assert (p<=q) by (apply M;auto);lia].
 - rewrite Bool.andb_false_r;split;[discriminate|intros [q [[O R] K]];exfalso;apply (S q);pose proof (SparseSeek.covers_bounds true rs 0 q K);split;[lia|];split;[exact O|now left]]. Qed.
Definition unchanged limit old req := match EditExtent.plan limit old req with EditExtent.Keep=>true|_=>false end.
Theorem keep_resize limit old n : (old<=limit)%N -> (unchanged limit old (EditExtent.Resize n)=true <-> n=old).
Proof. intro H;unfold unchanged;rewrite <- (EditExtent.resize_keep _ _ _ H);destruct (EditExtent.plan _ _ _);intuition discriminate. Qed.
Theorem keep_empty limit old off : unchanged limit old (EditExtent.Write off 0)=true.
Proof. unfold unchanged;now rewrite EditExtent.write_empty. Qed.
