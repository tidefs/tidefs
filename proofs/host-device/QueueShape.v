(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.
Definition minimum := 1.
Definition default_max := 4.
Definition ceiling := 4096.
Definition automatic available := Nat.max minimum (Nat.min default_max available).
Definition valid q := (minimum <=? q) && (q <=? ceiling).
Definition choose available requested := match requested with
 | None=>Some (automatic available) | Some q=>if valid q then Some q else None end.
Definition exact q depth actual_q actual_depth :=
 (q =? actual_q) && (depth =? actual_depth).
Theorem default_range a : 1 <= automatic a <= 4 /\ (a>0 -> automatic a<=a).
Proof. unfold automatic,minimum,default_max;lia. Qed.
Theorem explicit_exact a q n : choose a (Some q)=Some n <-> q=n /\ 1<=q<=ceiling.
Proof. change ((if valid q then Some q else None)=Some n <-> q=n /\ 1<=q<=ceiling).
 destruct (valid q) eqn:E; unfold valid in E.
 - apply andb_true_iff in E. destruct E as [L H]. apply Nat.leb_le in L,H. split.
   + intro A. injection A as A. exact (conj A (conj L H)).
   + intros [A _]. now rewrite A.
 - apply andb_false_iff in E. split;[discriminate|intros [_ [L H]];destruct E as [E|E];apply Nat.leb_gt in E;unfold minimum in *;lia]. Qed.
Theorem queue_setup_exact q d aq ad : exact q d aq ad=true <-> q=aq /\ d=ad.
Proof. unfold exact;rewrite andb_true_iff,!Nat.eqb_eq;tauto. Qed.
Theorem admitted_slot_bounds a opt q d aq ad queue tag :
 choose a opt=Some q -> exact q d aq ad=true -> queue<q -> tag<d -> queue<aq /\ tag<ad.
Proof. intros _ E;apply queue_setup_exact in E;lia. Qed.
