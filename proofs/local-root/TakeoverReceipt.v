(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool Strings.String.
(* Records include the parent digest; two valid generation numbers alone are
   insufficient. The scanner supplies independently decoded observations. *)
Definition mirror {A} (eqd:forall x y:A,{x=y}+{x<>y}) (p b:option A) :=
 match p,b with Some x,Some y=>if eqd x y then Some x else None |_,_=>None end.
Lemma mirror_exact {A} eqd (p b:option A) r : mirror eqd p b=Some r <-> p=Some r /\ b=Some r.
Proof. destruct p as [x|],b as [y|];simpl;try solve [intuition congruence]. destruct (eqd x y);intuition congruence. Qed.
Definition pairs_with {V A R} (both:R->R->R) (matches:V->A->R) old new prior successor :=
 both (matches old prior) (matches new successor).
Definition matches_record {A} (eqd:forall x y:A,{x=y}+{x<>y}) v expected :=
 match v with Some x=>if eqd x expected then true else false |None=>false end.
Lemma matches_exact {A} eqd v (r:A) : matches_record eqd v r=true <-> v=Some r.
Proof. destruct v as [x|];simpl;[destruct (eqd x r)|];intuition congruence. Qed.
Definition paired {A} eqd (p b x y:option A) prior successor :=
 pairs_with andb (matches_record eqd) (mirror eqd p b) (mirror eqd x y) prior successor.
Theorem pairs_exact {A} eqd p b x y (prior successor:A) : paired eqd p b x y prior successor=true <->
 p=Some prior /\ b=Some prior /\ x=Some successor /\ y=Some successor.
Proof. unfold paired,pairs_with;rewrite andb_true_iff,!matches_exact,!mirror_exact;tauto. Qed.
Local Open Scope string_scope.
Definition code:=pairs_with (fun a b=>a++" && "++b) (fun seen wanted=>seen++" == Some("++wanted++")")
 "old_pair" "new_pair" "prior" "successor".
Set Printing Width 1000.
Redirect "takeover-pairs" Eval vm_compute in code.
