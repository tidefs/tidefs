(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool NArith.NArith Strings.String.

(* The map supplies the first observation at the whole FrameKey. An exact
   match authorizes the binding, not the contents of a new physical copy. *)
Definition agree_with {B A} (branch:B->A->A->A) (same:B) (accept reject:A) :=
 branch same accept reject.
Section Binding.
Context {Digest:Type} (same:Digest->Digest->bool)
 (reflects:forall a b,same a b=true <-> a=b).
Definition Contents := (Digest*N)%type.
Definition equal (p q:Contents) := same (fst p) (fst q) && N.eqb (snd p) (snd q).
Lemma equal_exact p q : equal p q=true <-> p=q.
Proof. destruct p,q;unfold equal;cbn;rewrite andb_true_iff,reflects,N.eqb_eq;intuition congruence. Qed.
Definition bind (old:option Contents) p :=
 match old with None=>(true,Some p) | Some q=>
 agree_with (fun yes a b=>if yes:bool then a else b) (equal q p) (true,old) (false,old) end.
Theorem occupied_exact q p : fst (bind (Some q) p)=true <-> q=p.
Proof. cbn;unfold agree_with;destruct (equal q p) eqn:E;cbn;
 rewrite <- equal_exact;rewrite E;intuition congruence. Qed.
Theorem preserves_first q p : snd (bind (Some q) p)=Some q.
Proof. cbn;unfold agree_with;destruct (equal q p);reflexivity. Qed.
Lemma first_binds p : bind None p=(true,Some p).
Proof. reflexivity. Qed.
End Binding.
Local Open Scope string_scope.
Definition code := agree_with
 (fun b yes no=>"{ if "++b++" { "++yes++" } else { "++no++" } }")
 "prior.get() == &contents" "Ok(())"
 "Err(Error::ConflictingFrameContents { generation: self.generation, revision: p.frame.key.version, offset: p.offset })".
Set Printing Width 1000.
Redirect "logical-binding" Eval vm_compute in code.
