(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool Arith.PeanoNat.
Require MoveReceipt Unlink PinObservation.
Import ListNotations.
Section Receipt.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N) (id:list N)
 (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}) (eqv:forall x y:CrashFileView.view,{x=y}+{x<>y}).
(* The last linked row was readable at this placement. In the successor the
   row is gone. An edit that leaves an alias is NOT evidence of a cut. *)
Definition removed a b name n p v := FileEditScope.find_inode n (FileBirth.ir b)=None /\
 exists e bs,FileBirth.lookup id name a=Some e /\ CrashFileView.inode e=n /\
 FileEditReceipt.observed hash disk ctx size eqp eqv p v e=true /\ FileEditBytes.whole hash disk ctx size e=Some bs.
Theorem unlink_issued a b name n p v bs : Unlink.cut hash disk ctx size id name n eqp eqv p v a b=Some(None,bs) -> removed a b name n p v.
Proof. intro H;apply Unlink.detached in H as (R&_&_&_&e&L&I&V&W);split;auto;exists e,bs;auto. Qed.
Theorem replacement_issued a b mode src dst obj victim bs :
 MoveReceipt.outcome mode src dst obj (Some victim) hash disk ctx size id eqp eqv a b=Some bs ->
 MoveReceipt.evicted (Some victim) b=Some (MoveReceipt.ino victim) ->
 removed a b dst (MoveReceipt.ino victim) (MoveReceipt.place victim) (MoveReceipt.file victim).
Proof. intros H E;apply MoveReceipt.matching in H as (_&T&V&_);specialize (V victim eq_refl) as [vs R];apply MoveReceipt.read_exact in R as (e&L&I&O&W);split;[pose proof (MoveReceipt.inode_rows _ _ _ T (MoveReceipt.ino victim)) as K;rewrite E in K;destruct (N.eq_dec _ _);congruence|exists e,vs;auto]. Qed.
End Receipt.
(* A seal is session-local: store the entire verified placement, not a byte
   digest or inode number. Generation only orders events in this writer. *)
(* The data-dependent predicates below also supply the Rust expressions. *)
Definition may_install {A} (both:A->A->A) (unsealed same:A) := both unsealed same.
Definition may_use {A} (both:A->A->A) (old_enough same:A) := both old_enough same.
Section Session.
Context {Root:Type} (eqr:forall r s:Root,{r=s}+{r<>s}).
Definition seal := (nat*Root)%type.
Definition install (decision:option seal) (prior:option seal) (p:Root) := match prior,decision with
 |None,Some(g,r)=>if eqr p r then Some(g,r) else None|_,_=>prior end.
Definition gate (linked:bool) (head:nat) (p:Root) (s:option seal) := match linked,s with
 |true,None=>true|false,Some(g,r)=>if eqr p r then Nat.leb g head else false|_,_=>false end.
Lemma cut_only d s p g r : install d s p=Some(g,r) <-> s=Some(g,r) \/ s=None /\ d=Some(g,r) /\ p=r.
Proof. unfold install;destruct s as [[h v]|],d as [[j w]|];try destruct (eqr p w);intuition congruence. Qed.
Lemma absent_needs_seal head p s : gate false head p s=true <-> exists g,s=Some(g,p) /\ g<=head.
Proof. unfold gate;destruct s as [[g r]|];[destruct (eqr p r) as [->|N]|];try rewrite Nat.leb_le;split;try discriminate;try (intros (u&E&_);congruence);[intro B;exists g;auto|intros (u&E&B);injection E as <-;auto]. Qed.
Lemma linked_never_uses_seal head p s : gate true head p s=true <-> s=None.
Proof. destruct s as [[g r]|];intuition discriminate. Qed.
(* Per-serial history since open. On allocation/reuse the history starts
   empty; one cannot inherit a witness by opening another handle. *)
Inductive history : list seal -> option seal -> Prop :=
| opened : history [] None
| finished log prior decision p : history log prior -> history (match decision with Some cut=>cut::log|None=>log end) (install decision prior p).
Lemma provenance log s : history log s -> forall cut,s=Some cut -> In cut log.
Proof. intro H;induction H;[discriminate|];intros [g r] E;apply cut_only in E as [Prev|(_&D&_)];[specialize (IHhistory _ Prev);destruct decision;cbn;auto|rewrite D;now left]. Qed.
Theorem detached_reply log head p s : history log s -> gate false head p s=true -> exists g,In(g,p) log /\ g<=head.
Proof. intros H A;apply absent_needs_seal in A as (g&S&B);exists g;split;auto;eapply provenance;eauto. Qed.
End Session.

Section Rendered.
Context {Root:Type} (eqr:forall r s:Root,{r=s}+{r<>s}).
Lemma installed_when prior p g r :
 (if may_install andb (match prior with None=>true|Some _=>false end) (if eqr p r then true else false) then Some(g,r) else prior) = install eqr (Some(g,r)) prior p.
Proof. unfold install,may_install;destruct prior, (eqr p r);reflexivity. Qed.
Lemma permitted_when g head p r : may_use andb (Nat.leb g head) (if eqr p r then true else false) = gate eqr false head p (Some(g,r)).
Proof. unfold gate,may_use;destruct (eqr p r),(Nat.leb g head);reflexivity. Qed.
End Rendered.
