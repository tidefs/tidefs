(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Require Import ImageMode.
Import ListNotations.
(* One regular-file inode, not a pathname. Assume atomic advisory locks on
   independent open file descriptions, held through their last close. *)
Inductive lock := Shared | Exclusive.
Definition requested m := match m with Reader=>Shared | Writer=>Exclusive end.
Definition compatible a b := match a,b with Shared,Shared=>true | _,_=>false end.
Definition acquire m holders := if forallb (compatible (requested m)) holders
 then Some (requested m::holders) else None.
Definition invariant hs := hs=[Exclusive] \/ Forall (eq Shared) hs.
Lemma shared_only h : compatible Shared h=true <-> Shared=h.
Proof. destruct h;cbn;intuition congruence. Qed.
Lemma shared_admit hs : forallb (compatible Shared) hs=true <-> Forall (eq Shared) hs.
Proof. rewrite forallb_forall,Forall_forall;setoid_rewrite shared_only;reflexivity. Qed.
Theorem writer_alone hs next : acquire Writer hs=Some next <-> hs=[] /\ next=[Exclusive].
Proof. destruct hs as [|h t];[cbn;intuition congruence|destruct h;cbn;intuition discriminate]. Qed.
Theorem reader_exact hs next : acquire Reader hs=Some next <-> Forall (eq Shared) hs /\ next=Shared::hs.
Proof. unfold acquire;cbn [requested]; destruct (forallb (compatible Shared) hs) eqn:E.
- apply shared_admit in E;intuition congruence.
- split;[discriminate|intros [A _];apply shared_admit in A;congruence]. Qed.
Theorem acquired_safe hs m next : acquire m hs=Some next -> invariant next.
Proof. destruct m;[rewrite reader_exact|rewrite writer_alone];intros [H ->];unfold invariant;[right;constructor;auto|left;reflexivity]. Qed.
Theorem close_preserves before held after : invariant (before++held::after) -> invariant (before++after).
Proof. unfold invariant;intros [E|H].
- right. destruct before as [|h t];cbn in E|-*;[injection E as _ A;subst after;constructor|]. destruct t; discriminate.
- right;apply Forall_app in H as [L R];inversion R;apply Forall_app;auto. Qed.
(* The create program prepares a private descriptor, sizes it, and publishes
   without replacement. Preparation for export includes the lock grant. *)
Require Import ImageCreate.
Definition create_export t cap prepare lease size publish :=
 ImageCreate.create t cap (prepare && lease) size publish.
Theorem visible_needs_lease t cap a l s p :
 published (create_export t cap a l s p)=true <-> t=Vacant /\ a=true /\ l=true /\ s=true /\ p=true.
Proof. unfold create_export;rewrite publish_exact,andb_true_iff;tauto. Qed.
