(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Strings.String.
Import ListNotations.
Section Walk.
Context {Placement : Type}.
Variable equal : Placement -> Placement -> bool.
Hypothesis reflects : forall a b, equal a b = true <-> a = b.
Variable authentic : Placement -> bool.
(* The mark is for this one locked walk. A subsequent edge cannot run
   after a read failure. Match full member, position, allocation identity,
   frame identity, size and digest, not only physical offset. *)
Definition observation (seen : option Placement) p :=
  match seen with None => authentic p | Some q => equal q p end.
Theorem no_lost_authentication seen p :
  (forall q, seen = Some q -> authentic q = true) ->
  observation seen p = true -> authentic p = true.
Proof.
  intros H; destruct seen as [q|]; simpl; auto.
  intros E; apply reflects in E; subst; auto.
Qed.
Theorem conflicting_binding_refused p q : p <> q -> observation (Some q) p = false.
Proof.
  intros N; simpl; destruct (equal q p) eqn:E; auto.
  apply reflects in E; subst; contradiction.
Qed.
End Walk.
(* The graph does not consume frame bytes. Both implementations take the
   same first-observation branch and propagate the same verifier failure. *)
Definition first_with {B A} (branch:B->A->A->A) (first:B) (verify skip:A) :=
 branch first verify skip.
Section Projection.
Context {Err Payload:Type}.
Definition erase (r:Err+Payload) : Err+unit := match r with
 | inl e=>inl e | inr _=>inr tt end.
Definition verify_only first (read:Err+Payload) :=
 first_with (fun yes a b=>if yes:bool then a else b) first (erase read) (inr tt).
Theorem verification_exact first (read:Err+Payload) :
 verify_only first read=match first with true=>erase read | false=>inr tt end.
Proof. destruct first;reflexivity. Qed.
Theorem first_failure e : forall read, read=inl e -> verify_only true read=inl e.
Proof. intros read ->;reflexivity. Qed.
Theorem repeat_skips_verification read : verify_only false read=inr tt.
Proof. reflexivity. Qed.
End Projection.
Local Open Scope string_scope.
Set Printing Width 10000.
Redirect "read-shared-frame" Eval compute in "match prior { None => true, Some(_) => false }".
Definition verify_shared_code := first_with
 (fun b yes no=>"{ if "++b++" { "++yes++" } else { "++no++" } }")
 "self.shared_frame(p)?" "self.reader.verify_frame(&p)" "Ok(())".
Redirect "verify-shared-data" Eval vm_compute in verify_shared_code.
