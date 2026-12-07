(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.
Section Labels.
Context {Id Sector Size : Type}.
Variable encode : Id -> Size -> Sector.
Variable candidate : Sector -> Id.
Variable eqb : Sector -> Sector -> bool.
Hypothesis equality : forall a b, eqb a b=true <-> a=b.
(* Encoding includes measured size, constant fields, padding and checksum.
   Discovery never treats two equal but noncanonical sectors as an identity. *)
Definition pair_ok a b := a && b.
Definition select (expected:option Id) (sz:Size) (primary backup:Sector) :=
 let id:=match expected with Some i=>i | None=>candidate primary end in
 let ref:=encode id sz in if pair_ok (eqb primary ref) (eqb backup ref) then Some id else None.
Theorem select_exact expected sz p b i : select expected sz p b=Some i <->
 i=(match expected with Some e=>e | None=>candidate p end) /\ p=encode i sz /\ b=encode i sz.
Proof. unfold select;set (id:=match expected with Some e=>e | None=>candidate p end).
 destruct (pair_ok _ _) eqn:E;unfold pair_ok in E;split;intro H.
 - inversion H;subst;apply andb_true_iff in E as [A B];now apply equality in A,B.
 - destruct H as [-> _];reflexivity.
 - discriminate.
 - destruct H as [-> [A B]]. assert (T:eqb p (encode id sz) && eqb b (encode id sz)=true) by (apply andb_true_iff;split;apply equality;assumption). congruence.
Qed.
Theorem discovery_binds_open sz p b i : select None sz p b=Some i -> select (Some i) sz p b=Some i.
Proof. rewrite !select_exact;intuition. Qed.
End Labels.
Section Batch.
Context {A:Type}.
Fixpoint collect (rows:list(option A)) : option(list A) :=match rows with []=>Some []|head::tail=>
 match head,collect tail with Some x,Some xs=>Some(x::xs)|_,_=>None end end.
Theorem complete_only rows out : collect rows=Some out <->rows=map (@Some A) out.
Proof.
 split.
 - revert out; induction rows as [|[a|] rest IH]; intros out H; cbn in H.
   + inversion H; reflexivity.
   + destruct (collect rest) as [xs|] eqn:C; try discriminate.
     inversion H; subst. cbn. f_equal. apply IH. reflexivity.
   + discriminate.
 - intros ->; induction out as [|a rest IH]; cbn; [reflexivity|now rewrite IH].
Qed.
End Batch.

(* The adapter can keep just the authenticated fields and digest, not a
   second sector on its stack. This does not assume collision resistance:
   equality covers the fields, the reserved bytes and the digest itself. *)
Section SplitSector.
Context {Fields Padding Digest : Type}.
Variable reserved : Padding.
Variable hash : Fields -> Padding -> Digest.
Definition sector := (Fields * Padding * Digest)%type.
Definition encoded f : sector := (f, reserved, hash f reserved).
Definition body_is f (s:sector) := fst (fst s)=f /\ snd (fst s)=reserved.
Definition primary_is f (s:sector) := body_is f s /\ snd s=hash (fst (fst s)) (snd (fst s)).
Definition backup_is f (p b:sector) := body_is f b /\ snd b=snd p.
Theorem split_pair_exact f p b :
  primary_is f p /\ backup_is f p b <-> p=encoded f /\ b=encoded f.
Proof.
  destruct p as [[pf pp] pd], b as [[bf bp] bd].
  unfold primary_is, backup_is, body_is, encoded; cbn.
  split.
  - intros [[(-> & ->) ->] [(-> & ->) ->]]. auto.
  - intros [A B]. now inversion A; inversion B; subst.
Qed.
End SplitSector.
