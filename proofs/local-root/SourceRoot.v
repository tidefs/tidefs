(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool.
(* Read-only recovery has already applied the generation floor and validated
   the graph. The permit and the observed digest come from the same scan. *)
Definition gate {Test A} (choose:Test->A->A->A) (mismatch:Test) (refuse pass:A) := choose mismatch refuse pass.
Section Review.
Context {Digest Permit Error:Type} (eqd:forall x y:Digest,{x=y}+{x<>y}) (mismatch_error:Error).
Variable digest:Permit->Digest.
Definition differs (expected:option Digest) p := match expected with
 | Some d=>if eqd d (digest p) then false else true | None=>false end.
Definition review (expected:option Digest) (scan:Error+Permit) : Error+Permit := match scan with
 | inl e=>inl e | inr p=>gate (fun (b:bool) x y=>if b then x else y) (differs expected p) (inl mismatch_error) (inr p) end.
Theorem permit_exact expected scan p : review expected scan=inr p <-> scan=inr p /\ (expected=None \/ expected=Some(digest p)).
Proof. unfold review,gate,differs;destruct scan as [e|q],expected as [d|];simpl;try destruct (eqd d (digest q));intuition congruence. Qed.
Theorem failed_scan_preserved expected e : review expected (inl e)=inl e.
Proof. reflexivity. Qed.
(* All repair, staging and publication effects are in the continuation. A
   stale request neither calls it nor changes the incoming state. *)
Definition run {S A} expected scan (state:S) (take:Permit->S->(Error+A)*S) := match review expected scan with
 | inl e=>(inl e,state) | inr p=>take p state end.
Theorem stale_before_takeover {S A} d p (s:S) (take:Permit->S->(Error+A)*S) : d<>digest p -> run (Some d) (inr p) s take=(inl mismatch_error,s).
Proof. unfold run,review,gate,differs;destruct (eqd d (digest p));congruence. Qed.
End Review.
