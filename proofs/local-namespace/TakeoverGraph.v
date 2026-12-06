(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require PoolTrace SelectedFile SelectedRepair PredecessorCut TakeoverReview Frame RootCatalog RootHeader Frontier Catalog FilesystemTrace LiveGraph.
Import ListNotations.
Definition same_previous a b := match a,b with Some x,Some y=>SelectedRepair.eqr x y |None,None=>true|_,_=>false end.
Lemma previous_exact a b : same_previous a b=true <-> a=b.
Proof. destruct a,b;cbn [same_previous];rewrite ?SelectedRepair.equality;intuition congruence. Qed.
Definition anchors {B} (both:B->B->B) tip prior frontier := both tip (both prior frontier).
Lemma visited {A B} (f:A->option B) xs ys : Forall2 (fun x y=>f x=Some y) xs ys -> forall x,In x xs -> exists y,f x=Some y.
Proof. intro H;induction H;intros a I;[contradiction|destruct I as [<-|I];eauto]. Qed.
Section Gate.
(* disk is the held member AFTER all repair and optional allocator appends.
   No read, catalog or walk state from the earlier admission is reused. *)
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (c:RootHeader.context) (size:N)
 (rows:N->list (list N)->list (list N)->bool) (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y})
 (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y}) (admit:list Catalog.envelope->bool).
Local Abbreviation valid := (PoolTrace.validate hash disk c size rows eqp eqk eqc).
Local Abbreviation recover := (SelectedFile.recover hash disk c size valid).
Definition read_view wanted previous first rs := match recover rs with None=>None|Some v=>let r:=SelectedFile.source v in
 match Frontier.read_root hash disk c size (RootCatalog.roots r) with None=>None|Some fr=>
 if anchors andb (SelectedRepair.eqr r wanted) (same_previous (PredecessorCut.previous rs) previous) (fr=?first)%N
 then Some v else None end end.
Definition review wanted previous first rs := match read_view wanted previous first rs with
 | Some v=>if admit (SelectedFile.entries v) then Some (SelectedFile.entries v) else None
 | None=>None end.
Lemma view_exact wanted previous first rs v : read_view wanted previous first rs=Some v <->
 recover rs=Some v /\ SelectedFile.source v=wanted /\ PredecessorCut.previous rs=previous /\
 Frontier.read_root hash disk c size (RootCatalog.roots wanted)=Some first.
Proof. unfold read_view;destruct (recover rs) as [u|];[|intuition discriminate].
 destruct (Frontier.read_root hash disk c size (RootCatalog.roots (SelectedFile.source u))) as [fr|] eqn:F.
 - destruct (anchors _ _ _ _) eqn:A;unfold anchors in A.
   + rewrite !Bool.andb_true_iff,SelectedRepair.equality,previous_exact,N.eqb_eq in A.
     destruct A as (E&P&B);subst;intuition congruence.
   + split;[discriminate|]. intros ([= <-]&E&P&G);rewrite E in F;assert (fr=first) by congruence;subst.
     rewrite (proj2 (SelectedRepair.equality _ _) eq_refl),(proj2 (previous_exact _ _) eq_refl),N.eqb_refl in A;discriminate.
 - split;[discriminate|intros ([= <-]&E&_&G);congruence]. Qed.
Theorem reviewed_catalog wanted previous first rs es : review wanted previous first rs=Some es <->
 exists v,recover rs=Some v /\ SelectedFile.source v=wanted /\ PredecessorCut.previous rs=previous /\
 Frontier.read_root hash disk c size (RootCatalog.roots wanted)=Some first /\ admit es=true /\ es=SelectedFile.entries v.
Proof. unfold review;split.
 - destruct (read_view _ _ _ _) as [v|] eqn:R;try discriminate.
   destruct (admit _) eqn:A;try discriminate;intros [= <-];apply view_exact in R;exists v;tauto.
 - intros (v&R&E&P&F&A&->);rewrite (proj2 (view_exact _ _ _ _ _) (conj R (conj E (conj P F)))),A;reflexivity. Qed.
Theorem every_rechecked wanted prior first pre tip es : review wanted prior first (pre++[tip])=Some es -> tip=wanted /\
 RootCatalog.load hash disk size c (RootCatalog.roots tip)=Some es /\ forall e,In e es -> exists ps,PoolTrace.entry hash disk c size rows (SelectedFile.revision tip) e=Some ps.
Proof. rewrite reviewed_catalog;intros (v&R&Source&P&F&A&->);pose proof (SelectedFile.last_view _ _ _ _ _ _ _ _ R) as (Tip&C).
 destruct (PoolTrace.selected_every_dataset _ _ _ _ _ _ _ _ _ _ _ R) as (l&vs&_&All&_). split;[congruence|];split;auto.
 eapply visited;exact All. Qed.
Theorem retained_failure wanted prior first pre bad post es e : RootCatalog.load hash disk size c (RootCatalog.roots bad)=Some es -> In e es ->
 PoolTrace.entry hash disk c size rows (SelectedFile.revision bad) e=None -> review wanted prior first (pre++bad::post)=None.
Proof. intros Cat I Fail;unfold review,read_view,SelectedFile.recover;rewrite SelectedFile.stop_before_tip;[reflexivity|]. intro prev;unfold SelectedFile.load,RootCatalog.checked_visit,SelectedFile.visit;rewrite Cat;unfold PoolTrace.validate,LiveGraph.validate,PoolTrace.trace.
 assert (X:PoolTrace.collect (PoolTrace.entry hash disk c size rows (SelectedFile.revision bad)) es=None).
 { destruct (PoolTrace.collect _ _) as [ps|] eqn:E;auto. destruct (PoolTrace.every_occurrence _ _ _ _ E I) as (p&InP&Got);congruence. }
 rewrite X;destruct (PoolTrace.life _ _ _ _ _),(Frontier.read_root _ _ _ _ _);reflexivity. Qed.
Definition gate budget same cursor newroots wanted prior first rs := if TakeoverReview.review budget same cursor hash disk c size newroots then review wanted prior first rs else None.
Theorem allocator_and_graph budget same cursor newroots wanted prior first pre tip es : gate budget same cursor newroots wanted prior first (pre++[tip])=Some es ->
 Frontier.read_root hash disk c size newroots=Some (N.of_nat cursor) /\ RootCatalog.load hash disk size c (RootCatalog.roots wanted)=Some es /\
 forall e,In e es -> exists ps,PoolTrace.entry hash disk c size rows (SelectedFile.revision wanted) e=Some ps.
Proof. unfold gate;destruct (TakeoverReview.review _ _ _ _ _ _ _ _) eqn:A;try discriminate;intro V;apply TakeoverReview.reviewed_exact in A as [-> [F _]];apply every_rechecked in V as [-> [D E]];auto. Qed.
End Gate.
