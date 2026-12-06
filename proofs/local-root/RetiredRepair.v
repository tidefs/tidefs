(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List.
Require Import DescriptorRepair RepairStatus.
Section ExactCopy.
Context {Record Graph:Type}.
(* Graph includes the entire verified live and retired inventory. A successful
   plan returns the same graph, not a new generation or a writer capability. *)
Definition repair (exclusive exact verified:bool) (g:Graph) (p q:@pair Record) :=
 if exclusive && exact && verified then
 match run p q with None=>None | Some (a,b)=>Some (g,a,b) end else None.
Theorem receipt_same e d v g p q g' a b : repair e d v g p q=Some(g',a,b) ->
 e=true /\ d=true /\ v=true /\ g'=g /\ records p=records a /\ records q=records b /\ plan a b=Some 0.
Proof. unfold repair;destruct (e && d && v) eqn:E;[|discriminate].
 rewrite !andb_true_iff in E. destruct (run p q) as [[x y]|] eqn:R;[|discriminate].
 intros [= <- <- <-]. pose proof (repaired_status _ _ _ _ R) as P.
 unfold run in R. destruct (restore p) eqn:H;[|discriminate]; destruct (restore q) eqn:J;[|discriminate]; inversion R;subst.
 apply copy_preserves in H; apply copy_preserves in J;tauto. Qed.
Theorem status_matches_verified_repair g p q : (exists n,plan p q=Some n) <-> (exists a b,repair true true true g p q=Some(g,a,b)).
Proof. split.
 - intros [n H];apply report_count_exact in H as [[a [b H]] _]. exists a,b;unfold repair;cbn;rewrite H;reflexivity.
 - intros [a [b H]];unfold repair in H;cbn in H;destruct (run p q) as [[x y]|] eqn:R;[|discriminate]. exists (singles p+singles q);apply report_count_exact;split;[exists x,y;exact R|reflexivity].
Qed.
End ExactCopy.
