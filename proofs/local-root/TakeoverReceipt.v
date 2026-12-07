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

(* The caller can distinguish a publisher error, a returned stamp followed
   by a failed final read, and a verified owner. A publication error says
   nothing about which sectors a later reader might see. *)
Section Completion.
Context {Stamp Cause Writer : Type}.
Inductive outcome := PublicationError (e:Cause) | Unverified (p:Stamp) (e:Cause) | Opened (w:Writer).
Definition complete (publication:(Cause+Stamp)%type) (verify:Stamp->(Cause+Writer)%type) :=
 match publication with inl e=>PublicationError e | inr p=>
 match verify p with inl e=>Unverified p e | inr w=>Opened w end end.
Theorem unverified_exact pub check p e : complete pub check=Unverified p e <-> pub=inr p /\ check p=inl e.
Proof. destruct pub as [c|s];cbn;[intuition congruence|]. destruct (check s) eqn:E;intuition congruence. Qed.
Theorem opened_exact pub check w : complete pub check=Opened w <-> exists p, pub=inr p /\ check p=inr w.
Proof. destruct pub as [c|s];cbn.
 - split;[discriminate|intros [p [H _]];discriminate].
 - destruct (check s) eqn:E;split;intros H;try discriminate.
   + destruct H as [p [[= <-] A]];congruence.
   + injection H as <-;eauto.
   + destruct H as [p [[= <-] A]];congruence. Qed.
End Completion.
