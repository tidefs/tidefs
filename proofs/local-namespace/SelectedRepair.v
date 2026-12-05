(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.Byte Lists.List NArith.NArith Arith.PeanoNat Lia.
Require RootSector RootHeader RootReferences RootCatalog RepairReview RootPublication.
Import ListNotations.
Definition rank r := N.to_nat (RootHeader.generation (RootCatalog.head r)).
Definition evidence (eqr:RootCatalog.record->RootCatalog.record->bool) expected s := match s with RootCatalog.Blank|RootCatalog.Damaged=>RepairReview.Missing | RootCatalog.Present r=>
 if eqr r expected then RepairReview.Exact else if rank r+2=?rank expected then RepairReview.TwoBehind else RepairReview.Foreign end.
Definition classify (eqr:RootCatalog.record->RootCatalog.record->bool) expected p b := RepairReview.choose (evidence eqr expected p) (evidence eqr expected b).
Definition record_dec (a b:RootCatalog.record) : {a=b}+{a<>b}.
Proof. repeat first [apply N.eq_dec | apply (list_eq_dec Byte.byte_eq_dec) | decide equality]. Defined.
Definition eqr a b := if record_dec a b then true else false.
Lemma equality a b : eqr a b=true <-> a=b.
Proof. unfold eqr;destruct (record_dec a b);intuition congruence. Qed.
Lemma exact_record r s : evidence eqr r s=RepairReview.Exact <-> s=RootCatalog.Present r.
Proof. destruct s as [| |x];unfold evidence;try (split;discriminate).
 destruct (eqr x r) eqn:E;[apply equality in E;subst;intuition congruence|]. destruct (rank x+2=?rank r);split;try discriminate;intros [= ->];rewrite (proj2 (equality _ _) eq_refl) in E;discriminate. Qed.
Definition image seal ctx r := RootSector.serialize seal ctx (RootCatalog.head r) (RootCatalog.roots r).
Lemma source_bytes seal ctx size parity raw slot r : RootHeader.sized ctx -> RootCatalog.observed seal ctx size parity raw slot -> evidence eqr r slot=RepairReview.Exact -> raw=image seal ctx r /\ RootCatalog.stamp r=seal (RootSector.payload ctx (RootCatalog.head r) (RootCatalog.roots r)).
Proof. intros Sz [L H] E;apply exact_record in E;subst slot;unfold RootCatalog.inspect in H;destruct (RootSector.classify _ _ _ _ _) as [[]|h rs tag] eqn:C;try discriminate;injection H as <-;apply (RootSector.sector_exact _ _ _ _ _ _ _ _ Sz L) in C as [_ [I T]];auto. Qed.
Theorem ready_pair seal ctx size parity p b sp sb r : RootHeader.sized ctx -> RootCatalog.observed seal ctx size parity p sp -> RootCatalog.observed seal ctx size parity b sb ->
 classify eqr r sp sb=RepairReview.Already -> p=image seal ctx r /\ b=image seal ctx r.
Proof. intros Sz P B OK;apply RepairReview.already_exact in OK as [E F];split;[eapply (proj1 (source_bytes _ _ _ _ _ _ _ Sz P E))|eapply (proj1 (source_bytes _ _ _ _ _ _ _ Sz B F))]. Qed.
Theorem repaired_pair seal ctx size parity p b sp sb r dest read eqbytes : RootHeader.sized ctx -> RootCatalog.observed seal ctx size parity p sp -> RootCatalog.observed seal ctx size parity b sb ->
 classify eqr r sp sb=RepairReview.Restore dest -> let witness:=match dest with RootPublication.Primary=>b|RootPublication.Backup=>p end in
 RepairReview.confirmed eqbytes witness read dest=true -> forall c,read c=Some (image seal ctx r).
Proof. intros Sz P B OK;apply RepairReview.choose_exact in OK as [[-> [E _]]|[-> [E _]]];cbv zeta;rewrite RepairReview.confirmed_exact;[erewrite <- (proj1 (source_bytes _ _ _ _ _ _ _ Sz B E))|erewrite <- (proj1 (source_bytes _ _ _ _ _ _ _ Sz P E))];auto. Qed.
(* Examples are independent of any concrete digest collision: matching a
   reported stamp is not evidence that the whole validated record matches. *)
Theorem other_record_refused r x : x<>r -> rank x=rank r -> classify eqr r (RootCatalog.Present r) (RootCatalog.Present x)=RepairReview.Refuse /\ classify eqr r (RootCatalog.Present x) (RootCatalog.Present r)=RepairReview.Refuse.
Proof. intros Ne G;unfold classify,evidence;rewrite (proj2 (equality _ _) eq_refl);destruct (eqr x r) eqn:E;[apply equality in E;contradiction|rewrite G;assert (Z:(rank r+2=?rank r)=false) by (apply Nat.eqb_neq;lia);rewrite Z;auto]. Qed.
