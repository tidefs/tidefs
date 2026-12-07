(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith Bool Lia.
Import ListNotations.
(* shape includes volume identity, block size, discard and all device topology.
   Allocation, integer conversion and the backing resize may fail separately. *)
Inductive check := Nonempty | SameShape.
Definition checks := [Nonempty;SameShape].
Section Image.
 Context {shape:Type} (eq_shape:forall x y:shape,{x=y}+{x<>y}).
 Record geometry := G { fixed:shape; blocks:N }.
 Definition target g n := G (fixed g) n.
 Definition guard g t c := match c with
 | Nonempty=>negb (N.eqb (blocks t) 0)
 | SameShape=>if eq_shape (fixed g) (fixed t) then true else false end.
 Definition admits g t := forallb (guard g t) checks.
 Theorem admit_exact g t : admits g t=true <-> blocks t<>0%N /\ t=target g (blocks t).
 Proof. destruct g as [a n], t as [b m]. unfold admits, checks,guard,target;simpl.
  destruct (eq_shape a b);destruct m;simpl; intuition congruence. Qed.
 Definition resize g t (backing_ok:bool) := if admits g t && backing_ok then t else g.
 Theorem committed_count_only g t : resize g t true<>g -> resize g t true=target g (blocks t).
 Proof. unfold resize. destruct (admits g t) eqn:E; simpl;[apply admit_exact in E;tauto|congruence]. Qed.
 Theorem backing_failure_preserves g t : resize g t false=g.
 Proof. unfold resize;rewrite andb_false_r;reflexivity. Qed.
 (* Record each count before advancing to the next resize. *)
 Definition observed_counts g a b := let first:=resize g a true in
   (blocks first, blocks (resize first b true)).
 Theorem observed_counts_exact g a b : admits g a=true -> admits a b=true ->
   observed_counts g a b=(blocks a,blocks b).
 Proof. intros A B;unfold observed_counts,resize;rewrite A;simpl;rewrite B;reflexivity. Qed.
End Image.

(* The adapter fence serves both RAM and file images. A target must fit the
   signed host byte extent; representability is not a reservation of space. *)
Module Capacity.
 Local Open Scope N_scope.
 Inductive gate := NonzeroBytes | WithinExtent.
 Definition gates := [NonzeroBytes;WithinExtent].
 Definition passes bound bytes c := match c with
 | NonzeroBytes=>negb (bytes=?0) | WithinExtent=>bytes<=?bound end.
 Definition fits bound size count := forallb (passes bound (size*count)) gates.
 Theorem fits_exact bound size count : fits bound size count=true <->
   0<size /\ 0<count /\ size*count<=bound.
 Proof. unfold fits, gates, passes;cbn. rewrite andb_true_iff,andb_true_r,
  negb_true_iff,N.eqb_neq,N.leb_le. rewrite <- N.neq_mul_0. intuition lia. Qed.
 Definition issue bound size old next := negb (old=?next) && fits bound size next.
 Theorem issued_extent bound size old next : issue bound size old next=true <->
   next<>old /\ 0<size /\ 0<next /\ size*next<=bound.
 Proof. unfold issue. rewrite andb_true_iff,negb_true_iff,N.eqb_neq,fits_exact. intuition congruence. Qed.
End Capacity.
