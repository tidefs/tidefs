(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat Bool.Bool Lia.
Require RootPublication WriterSchedule RootCatalog RootSector SelectedFile RetainedSelection LabelReview RepairReview RepairAuthority VolumeCut GenesisScan.
Import ListNotations.
Local Abbreviation descriptor := (RootCatalog.describe RootSector.token).
Local Abbreviation version := VolumeCut.version.
Local Abbreviation keep := (RootCatalog.retain RootSector.token).
Definition previous {A} (rs:list A) := match rs with [p;_]|[_;p;_]=>Some p|_=>None end.
Definition protect plan := match plan with RepairReview.Restore RootPublication.Backup=>RepairReview.Already|x=>x end.
Lemma predecessor_policy r p b : let k:=RepairAuthority.Permit r None in
 protect (RepairAuthority.choose k p b)=RepairReview.Restore RootPublication.Primary <-> b=RootCatalog.Present r /\ (p=RootCatalog.Blank \/ p=RootCatalog.Damaged).
Proof. intro k;assert (C:forall x,RepairAuthority.evidence k (RootCatalog.Present x)=if SelectedRepair.eqr x r then RepairReview.Exact else RepairReview.Foreign).
 { intro x;rewrite RepairAuthority.present;unfold k,RepairAuthority.authorized_gap;cbn [RepairAuthority.selected RepairAuthority.authorized RepairAuthority.may_reuse];rewrite Bool.andb_false_r;reflexivity. }
 destruct p as [| |x],b as [| |y];unfold RepairAuthority.choose;rewrite ?C;try destruct (SelectedRepair.eqr x r) eqn:X;try destruct (SelectedRepair.eqr y r) eqn:Y;cbn;try apply SelectedRepair.equality in X;try apply SelectedRepair.equality in Y;try (assert (N:y<>r) by (intro H;subst;rewrite (proj2 (SelectedRepair.equality _ _) eq_refl) in Y;discriminate));intuition congruence. Qed.
Lemma previous_exact (rs:list RootCatalog.record) p : previous rs=Some p <-> exists prefix tip, (prefix=[] \/ exists g,prefix=[g]) /\ rs=prefix++[p;tip].
Proof. destruct rs as [|a [|b [|c [|d rest]]]];cbn [previous];split;try discriminate;try (intros (xs&t&[->|[x ->]]&E);discriminate);try (intros (xs&t&[->|[x ->]]&E);injection E as E;congruence);intros [= ->];[exists [],b|exists [a],c];split;auto;eauto. Qed.
Section Recovery.
Context {S:Type} (hash:Frame.hash_fn) (disk:Frame.disk) (size:BinNums.N) (ctx:RootHeader.context)
 (validate:option S->RootCatalog.record->list Catalog.envelope->option S).
Local Abbreviation visit := (SelectedFile.load hash disk ctx size validate).
Theorem verified_previous links floor ep eb op ob rs p v : GenesisScan.scan links floor ep eb op ob=GenesisScan.Retained rs ->
 SelectedFile.recover hash disk ctx size validate rs=Some v -> previous rs=Some p -> exists pre state vp,
 rs=pre++[p;SelectedFile.source v] /\ RetainedSelection.adjacent links (descriptor p) (descriptor (SelectedFile.source v))=true /\
 visit state p=Some vp /\ visit (Some vp) (SelectedFile.source v)=Some v.
Proof. intros Scan R Prev;apply previous_exact in Prev as (pre&tip&Shape&->). pose proof R as Tip.
 change (SelectedFile.recover hash disk ctx size validate (pre++[p]++[tip])=Some v) in Tip;rewrite app_assoc in Tip;apply SelectedFile.last_view in Tip as [-> _].
 destruct (GenesisScan.scan_retained links floor ep eb op ob (pre++[p]) tip ltac:(rewrite <-app_assoc;exact Scan)) as (es&os&E&O&P&F&C).
 destruct Shape as [->|[g ->]];cbn [app map RetainedSelection.chain] in C;repeat rewrite Bool.andb_true_iff in C;unfold SelectedFile.recover in R;cbn [app RootCatalog.walk] in R.
 - destruct (visit None p) as [vp|] eqn:V;try discriminate;destruct (visit (Some vp) tip) eqn:T;try discriminate;injection R as ->;exists [],None,vp;intuition.
 - destruct (visit None g) as [vg|] eqn:G;try discriminate;destruct (visit (Some vg) p) as [vp|] eqn:V;try discriminate;destruct (visit (Some vp) tip) eqn:T;try discriminate;injection R as ->;exists [g],(Some vg),vp;intuition. Qed.
End Recovery.
(* Availability, not just a conditional highest-generation bound. After
   protection the predecessor primary is exact. Its backup need not have
   been rewritten: blank and damaged copies are safe in this direction. *)
Definition safe r s := s=RootCatalog.Present r \/ s=RootCatalog.Blank \/ s=RootCatalog.Damaged.
Definition target oldb p n c := match c with RootPublication.AtBackup RootPublication.Unchanged=>(RootCatalog.Present p,oldb)|_=>VolumeCut.target p n c end.
Definition expected (p cur n:RootCatalog.record) c := match c with RootPublication.AtBackup RootPublication.Whole|RootPublication.AtPrimary RootPublication.Unchanged=>[p;cur;n]
 | RootPublication.AtBackup _=>[p;cur]|_=>[cur;n] end.
Lemma kept p n oldb c : safe p oldb -> version p+2=version n -> let '(a,b):=target oldb p n c in keep a b=Some (VolumeCut.rotated p n c).
Proof. intros S G;destruct c as [[]|o|];try apply (VolumeCut.retained p n _ G);cbn [target VolumeCut.rotated];destruct S as [-> | [-> | ->]];auto using VolumeCut.same. Qed.
Theorem rotate_available links floor even_target oldb p cur n t po bo : safe p oldb -> floor<=version cur ->
 version p+1=version cur -> version cur+1=version n -> RetainedSelection.adjacent links (descriptor p) (descriptor cur)=true ->
 RetainedSelection.adjacent links (descriptor cur) (descriptor n)=true -> let c:=LabelReview.cut_at t po bo in let '(a,b):=target oldb p n c in
 GenesisScan.rotate links floor even_target a b cur=GenesisScan.Retained (expected p cur n c).
Proof. intros Safe F A B L N c;pose proof (kept p n oldb c Safe ltac:(lia)) as K;destruct (target oldb p n c) as [a b];unfold GenesisScan.rotate,GenesisScan.scan;destruct even_target;rewrite K,VolumeCut.same;destruct c as [[]|[]|];cbn [VolumeCut.rotated expected app].
 all: unfold GenesisScan.order;cbn [fold_left].
 all: repeat match goal with |-context [GenesisScan.insert version [] ?x]=>change (GenesisScan.insert version [] x) with [x] end.
 all: repeat first [rewrite GenesisScan.insert_cons | match goal with |-context [GenesisScan.insert version [] ?x]=>change (GenesisScan.insert version [] x) with [x] end | match goal with |-context [?x <? ?y]=>destruct (Nat.ltb_spec x y);try lia end].
 all: unfold GenesisScan.finish;cbn [rev app GenesisScan.guards GenesisScan.decide GenesisScan.acceptable map RetainedSelection.chain length];rewrite ?L,?N;repeat match goal with |-context [?x <=? ?z]=>rewrite (proj2 (Nat.leb_le x z) ltac:(lia)) end;reflexivity. Qed.
Example without_primary_is_not_available cur links floor even_target : let d:=RootCatalog.Damaged in GenesisScan.rotate links floor even_target d d cur=GenesisScan.Refused GenesisScan.Ambiguous.
Proof. destruct even_target;cbv zeta;unfold GenesisScan.rotate,GenesisScan.scan;rewrite ?VolumeCut.same;reflexivity. Qed.
Definition during_repair o oldp p := match o with RootPublication.Unchanged=>oldp |RootPublication.Zeroed=>RootCatalog.Blank|RootPublication.Torn=>RootCatalog.Damaged|RootPublication.Whole=>RootCatalog.Present p end.
Theorem repair_available links floor even_target oldp p cur t po : (oldp=RootCatalog.Blank \/ oldp=RootCatalog.Damaged) -> floor<=version cur -> version p+1=version cur ->
 RetainedSelection.adjacent links (descriptor p) (descriptor cur)=true ->
 let s:=WriterSchedule.stopped (RepairReview.program RootPublication.Primary) t in let o:=WriterSchedule.survival (fst s) po in
 GenesisScan.rotate links floor even_target (during_repair o oldp p) (RootCatalog.Present p) cur=GenesisScan.Retained [p;cur].
Proof. intros M F A L s o;assert (K:keep (during_repair o oldp p) (RootCatalog.Present p)=Some [p]) by (destruct o;cbn [during_repair];try apply VolumeCut.same;destruct M as [-> | ->];reflexivity).
 unfold GenesisScan.rotate,GenesisScan.scan;destruct even_target;rewrite K,VolumeCut.same;cbn [app];unfold GenesisScan.order;cbn [fold_left];repeat match goal with |-context [GenesisScan.insert version [] ?x]=>change (GenesisScan.insert version [] x) with [x] end;
 rewrite GenesisScan.insert_cons;match goal with |-context [?x <? ?y]=>destruct (Nat.ltb_spec x y);try lia end;change (GenesisScan.finish links floor [p;cur]=GenesisScan.Retained [p;cur]);unfold GenesisScan.finish;cbn [rev app GenesisScan.guards GenesisScan.decide GenesisScan.acceptable map RetainedSelection.chain length];rewrite L,(proj2 (Nat.leb_le _ _) F);reflexivity. Qed.
