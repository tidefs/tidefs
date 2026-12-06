(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith.PeanoNat Lia.
Import ListNotations.
(* Sizes count 512-byte sectors. Both samples come from the same open sysfs
   size attribute of the device we created, not the command's input buffer. *)
Inductive check := Receipt | Growth | Before | After | Deleted.
Definition checks := [Receipt; Growth; Before; After; Deleted].
Definition sample (x:option nat) n := match x with Some k=>Nat.eqb k n|None=>false end.
Definition holds (receipt deleted:bool) old target before after c := match c with
 | Receipt=>receipt | Growth=>(0<?old) && (old<?target)
 | Before=>sample before old | After=>sample after target | Deleted=>deleted end.
Definition verified receipt deleted old target before after :=
 forallb (holds receipt deleted old target before after) checks.
Lemma sample_exact x n : sample x n=true <-> x=Some n.
Proof. destruct x;cbn;[rewrite Nat.eqb_eq;split;congruence|split;discriminate]. Qed.
Theorem verified_exact r d old target b a : verified r d old target b a=true <->
 r=true /\ d=true /\ 0<old /\ old<target /\ b=Some old /\ a=Some target.
Proof. unfold verified,checks;cbn [forallb holds];rewrite !andb_true_iff,!Nat.ltb_lt,!sample_exact;tauto. Qed.
Corollary echo_is_not_observation old target b : verified true true old target b None=false.
Proof. destruct (verified _ _ _ _ _ _) eqn:E;auto. apply verified_exact in E;intuition discriminate. Qed.
