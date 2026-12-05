(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat Bool.Bool Lia.
Require RootCatalog RootSector SelectedFile GenesisScan RetainedSelection SelectedRepair RepairReview RootPublication.
Import ListNotations.
Local Abbreviation descriptor := (RootCatalog.describe RootSector.token).
Definition window {A B} (none:B) (some:A->B) (rs:list A) := match rs with [old;_;_]=>some old|_=>none end.
Definition ancestor := @window RootCatalog.record _ None (@Some _).
Lemma ancestor_exact rs old : ancestor rs=Some old <-> exists mid tip,rs=[old;mid;tip].
Proof. destruct rs as [|a [|b [|c [|d rest]]]];simpl.
 all: try solve [split;[discriminate|intros (?&?&E);discriminate]].
 split;[intros [= ->];eauto|intros (?&?&[= -> _ _]);reflexivity]. Qed.
Record permit := Permit {selected:RootCatalog.record; authorized:option RootCatalog.record}.
Definition may_reuse opt r := match opt with Some x=>SelectedRepair.eqr x r |None=>false end.
Lemma may_reuse_exact opt r : may_reuse opt r=true <-> opt=Some r.
Proof. destruct opt as [a|];unfold may_reuse;[rewrite SelectedRepair.equality;intuition congruence|intuition discriminate]. Qed.
Definition authorized_gap {B} (both:B->B->B) (gap same:B) := both gap same.
Definition evidence k s := match SelectedRepair.evidence SelectedRepair.eqr (selected k) s,s with
 |RepairReview.TwoBehind, RootCatalog.Present r=>if may_reuse (authorized k) r then RepairReview.TwoBehind else RepairReview.Foreign | e,_=>e end.
Definition choose k p b := RepairReview.choose (evidence k p) (evidence k b).
Lemma present k r : evidence k (RootCatalog.Present r)=if SelectedRepair.eqr r (selected k) then RepairReview.Exact else if (authorized_gap andb (SelectedRepair.rank r+2=?SelectedRepair.rank (selected k)) (may_reuse (authorized k) r)) then RepairReview.TwoBehind else RepairReview.Foreign.
Proof. unfold evidence,SelectedRepair.evidence;destruct (SelectedRepair.eqr r (selected k)),(SelectedRepair.rank r+2=?SelectedRepair.rank (selected k)), (may_reuse (authorized k) r);reflexivity. Qed.
Lemma live_exact k s : evidence k s=RepairReview.Exact <-> s=RootCatalog.Present (selected k).
Proof. destruct s as [| |r];try (split;discriminate);rewrite present;unfold authorized_gap;destruct (SelectedRepair.eqr _ _) eqn:E;[apply SelectedRepair.equality in E;subst;intuition congruence|]. destruct (_ && _);split;try discriminate;intros [= ->];rewrite (proj2 (SelectedRepair.equality _ _) eq_refl) in E;discriminate. Qed.
Theorem overwrite_valid k r b : choose k (RootCatalog.Present r) b=RepairReview.Restore RootPublication.Primary <-> b=RootCatalog.Present (selected k) /\ SelectedRepair.rank r+2=SelectedRepair.rank (selected k) /\ authorized k=Some r.
Proof. unfold choose;rewrite RepairReview.choose_exact,live_exact,present;unfold authorized_gap.
 destruct (SelectedRepair.eqr r (selected k)) eqn:E;[apply SelectedRepair.equality in E;subst r;intuition (discriminate || lia)|].
 rewrite <-(may_reuse_exact _ _),<-Nat.eqb_eq;destruct (_=?_), (may_reuse (authorized k) r);cbn;intuition congruence. Qed.
Lemma refines k p b d : choose k p b=RepairReview.Restore d -> SelectedRepair.classify SelectedRepair.eqr (selected k) p b=RepairReview.Restore d.
Proof. unfold choose,SelectedRepair.classify,evidence;destruct p,b;cbn [SelectedRepair.evidence];repeat match goal with |-context [if ?c then _ else _]=>destruct c end;destruct d;cbn;congruence. Qed.
Section Recovery.
Context {S:Type} (hash:Frame.hash_fn) (disk:Frame.disk) (size:BinNums.N) (ctx:RootHeader.context)
 (validate:option S->RootCatalog.record->list Catalog.envelope->option S).
Local Abbreviation recover := (SelectedFile.recover hash disk ctx size validate).
Local Abbreviation visit := (SelectedFile.load hash disk ctx size validate).
Definition issue rs := option_map (fun v=>Permit (SelectedFile.source v) (ancestor rs)) (recover rs).
Theorem issued_chain links floor ep eb op ob rs k r : GenesisScan.scan links floor ep eb op ob=GenesisScan.Retained rs -> issue rs=Some k -> authorized k=Some r ->
 exists mid v1 v2 v3,rs=[r;mid;selected k] /\ RetainedSelection.adjacent links (descriptor r) (descriptor mid)=true /\
 RetainedSelection.adjacent links (descriptor mid) (descriptor (selected k))=true /\ visit None r=Some v1 /\ visit (Some v1) mid=Some v2 /\ visit (Some v2) (selected k)=Some v3.
Proof. intros Scan;unfold issue;destruct (recover rs) as [v|] eqn:OK;try discriminate;intros [= <-];cbn [authorized selected];rewrite ancestor_exact;intros (mid&tip&->).
 pose proof OK as Source;change (recover ([r;mid]++[tip])=Some v) in Source;apply SelectedFile.last_view in Source as [-> _].
 destruct (GenesisScan.scan_retained _ _ _ _ _ _ [r;mid] tip Scan) as (es&os&E&O&P&F&C);cbn [app map RetainedSelection.chain] in C;repeat rewrite Bool.andb_true_iff in C.
 unfold SelectedFile.recover in OK;cbn [RootCatalog.walk] in OK;destruct (visit None r) as [a|] eqn:A;try discriminate;destruct (visit (Some a) mid) as [b|] eqn:B;try discriminate;destruct (visit (Some b) tip) as [c|] eqn:D;try discriminate;exists mid,a,b,c;intuition. Qed.
Theorem repair_only_visited links floor ep eb op ob rs k r b : GenesisScan.scan links floor ep eb op ob=GenesisScan.Retained rs -> issue rs=Some k -> choose k (RootCatalog.Present r) b=RepairReview.Restore RootPublication.Primary ->
 exists mid v1 v2 v3,rs=[r;mid;selected k] /\ b=RootCatalog.Present (selected k) /\ visit None r=Some v1 /\ visit (Some v1) mid=Some v2 /\ visit (Some v2) (selected k)=Some v3.
Proof. intros C I R;apply overwrite_valid in R as [-> [_ A]];destruct (issued_chain _ _ _ _ _ _ _ _ _ C I A) as (m&v1&v2&v3&H&_&_&A1&A2&A3);exists m,v1,v2,v3;auto. Qed.
End Recovery.
