(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith.PeanoNat Lia.
Import ListNotations.
(* Sizes count 512-byte sectors. Both samples come from the same open sysfs
   size attribute of the device we created, not the command's input buffer. *)
(* The resize probe prepares its entire read-only backing first. It may
   initially expose a nonempty prefix, never more than the service can read. *)
Definition prefix_ok initial backing := (0 <? initial) && (initial <=? backing).
Lemma prefix_exact i n : prefix_ok i n=true <-> 0<i /\ i<=n.
Proof. unfold prefix_ok;rewrite andb_true_iff,Nat.ltb_lt,Nat.leb_le;tauto. Qed.
Inductive check := Receipt | Growth | Before | After | Tail | Deleted.
Definition checks := [Receipt; Growth; Before; After; Tail; Deleted].
Definition sample (x:option nat) n := match x with Some k=>Nat.eqb k n|None=>false end.
Definition holds (receipt deleted tail:bool) old target before after c := match c with
 | Receipt=>receipt | Growth=>(0<?old) && (old<?target)
 | Before=>sample before old | After=>sample after target | Tail=>tail | Deleted=>deleted end.
Definition verified receipt deleted tail old target before after :=
 forallb (holds receipt deleted tail old target before after) checks.
Lemma sample_exact x n : sample x n=true <-> x=Some n.
Proof. destruct x;cbn;[rewrite Nat.eqb_eq;split;congruence|split;discriminate]. Qed.
Theorem verified_exact r d t old target b a : verified r d t old target b a=true <->
 r=true /\ d=true /\ t=true /\ 0<old /\ old<target /\ b=Some old /\ a=Some target.
Proof. unfold verified,checks;cbn [forallb holds];rewrite !andb_true_iff,!Nat.ltb_lt,!sample_exact;tauto. Qed.
Corollary echo_is_not_observation old target b : verified true true true old target b None=false.
Proof. destruct (verified _ _ _ _ _ _ _) eqn:E;auto. apply verified_exact in E;intuition discriminate. Qed.

Corollary unread_tail_refused old target b a : verified true true false old target b a=false.
Proof. destruct (verified _ _ _ _ _ _ _) eqn:E;auto. apply verified_exact in E;intuition discriminate. Qed.
