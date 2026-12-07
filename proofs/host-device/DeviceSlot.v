(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool.
Import ListNotations.
Local Open Scope N_scope.
(* UAPI uses one u32 sentinel. Zero is a concrete device (not 'unknown'). *)
Definition any_free := 2^32-1.
Inductive request := Fresh | Named (id:N).
Definition wire r := match r with Fresh=>any_free | Named id=>id end.
Inductive gate := Concrete | Matches (wanted:N).
Definition gates r := Concrete::match r with Fresh=>[] | Named id=>[Matches id] end.
Definition pass reply g := match g with Concrete=>negb (reply=?any_free) | Matches id=>reply=?id end.
Definition admit r reply := forallb (pass reply) (gates r).
Lemma admitted r n : admit r n=true <-> n<>any_free /\ match r with Fresh=>True | Named k=>n=k end.
Proof. destruct r;unfold admit,gates;cbn [forallb pass];rewrite !andb_true_iff,negb_true_iff,N.eqb_neq;try rewrite N.eqb_eq;tauto. Qed.
Lemma zero_is_concrete : admit Fresh 0=true. Proof. reflexivity. Qed.
Lemma recovery_exact k n : admit (Named k) n=true -> n=k.
Proof. rewrite admitted;tauto. Qed.
(* Linux serializes fresh allocation and returns an unused id. We do not
   model the kernel allocator, sysfs, or reuse after the device is deleted. *)
Definition publish used n := if admit Fresh n && negb (existsb (N.eqb n) used) then Some (n::used) else None.
Theorem publish_disjoint used n next : publish used n=Some next ->
 next=n::used /\ ~In n used /\ n<>any_free.
Proof. unfold publish. destruct (_ && _) eqn:E;[|discriminate]. intros [= <-].
 apply andb_true_iff in E as [A B]. apply admitted in A. apply negb_true_iff in B.
 split;[reflexivity|]. split;[|tauto]. intro H. assert (existsb (N.eqb n) used=true) as C
 by (apply existsb_exists;exists n;split;[assumption|apply N.eqb_refl]). congruence. Qed.
Theorem two_live_disjoint used a b first second : publish used a=Some first ->
 publish first b=Some second -> a<>b.
Proof. intros A B. apply publish_disjoint in A as [-> _]. apply publish_disjoint in B as [_ [H _]]. simpl in H;tauto. Qed.

(* A diagnostic owns one temporary allocation. Releasing exactly that slot
   must leave all previously occupied slots, live or retained, unchanged. *)
Definition release (id : N) (used : list N) := remove N.eq_dec id used.
Theorem temporary_slot_roundtrip used id during :
  publish used id = Some during -> release id during = used.
Proof.
  intro H. apply publish_disjoint in H as [-> [A _]]. unfold release.
  simpl. destruct (N.eq_dec id id) as [_|E]; [|contradiction].
  apply notin_remove. exact A.
Qed.
