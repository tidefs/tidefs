(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat Sorting.Sorted Sorting.Permutation Bool.Bool Lia.
Require RootCatalog RootSector RetainedSelection RootPublication LabelReview VolumeCut.
Import ListNotations.
Local Abbreviation descriptor := (RootCatalog.describe RootSector.token).
Local Abbreviation version := VolumeCut.version.
Local Abbreviation keep := (RootCatalog.retain RootSector.token).
(* Insert behind equal generations. There are at most four input records;
   ancestry will reject equal generations, never silently discard one. *)
Section Ordering.
Context {A:Type} (key:A->nat).
Definition ahead {V B} (less:V->V->B) (incoming existing:V) := less incoming existing.
Fixpoint position r (xs:list A) := match xs with []=>0 | x::rest=>if ahead Nat.ltb (key r) (key x) then 0 else S (position r rest) end.
Definition insert xs r := let n:=position r xs in firstn n xs ++ r::skipn n xs.
Definition order (xs:list A) := fold_left insert xs [].
Lemma insert_cons x xs r : insert (x::xs) r=if key r <? key x then r::x::xs else x::insert xs r.
Proof. unfold insert at 1;cbn [position ahead];unfold ahead;destruct (_<?_);reflexivity. Qed.
Lemma insert_perm xs r : Permutation (r::xs) (insert xs r).
Proof. unfold insert;rewrite <-(firstn_skipn (position r xs) xs) at 1. apply Permutation_middle. Qed.
Lemma insert_sorted xs r : StronglySorted (fun a b=>key a<=key b) xs -> StronglySorted (fun a b=>key a<=key b) (insert xs r).
Proof. induction 1 as [|x xs Sorted IH All];[repeat constructor|]. rewrite insert_cons;destruct (Nat.ltb_spec (key r) (key x)) as [L|L].
 - constructor;[now constructor|constructor;[lia|eapply Forall_impl;[|exact All];cbn;intros;lia]].
 - constructor;auto;apply Forall_forall;intros y I;apply (Permutation_in _ (Permutation_sym (insert_perm xs r))) in I as [<-|I];[lia|now apply (proj1 (Forall_forall _ _) All)]. Qed.
Theorem ordered xs : Permutation xs (order xs) /\ StronglySorted (fun a b=>key a<=key b) (order xs).
Proof. unfold order;assert (Aux:forall rest acc, StronglySorted (fun a b=>key a<=key b) acc -> Permutation (acc++rest) (fold_left insert rest acc) /\ StronglySorted (fun a b=>key a<=key b) (fold_left insert rest acc)).
 { induction rest as [|x rest IH];intros acc S;cbn [fold_left];[now rewrite app_nil_r|]. destruct (IH (insert acc x) (insert_sorted _ _ S)) as [P Good];split;auto;eapply Permutation_trans;[|exact P].
   eapply Permutation_trans;[apply Permutation_sym,Permutation_middle|];change (Permutation ((x::acc)++rest) (insert acc x++rest));apply Permutation_app_tail,insert_perm. }
 apply (Aux xs []);constructor. Qed.
End Ordering.
Inductive fault := NoRoot | BelowFloor | Ambiguous.
Inductive result := Refused (why:fault) | Retained (rs:list RootCatalog.record).
Inductive guard := Floor | History | Ancestry.
Definition guards := [Floor;History;Ancestry].
Definition failed g := match g with Floor=>BelowFloor|_=>Ambiguous end.
Definition history_with {V B} (leq eq:V->V->B) (both either:B->B->B) (not_:B->B) (one three n g:V) :=
 both (leq n three) (either (not_ (eq n one)) (eq g one)).
Definition history := history_with Nat.leb Nat.eqb andb orb negb 1 3.
Definition acceptable links minimum rs tip c := match c with Floor=>minimum<=?version tip |History=>history (length rs) (version tip)
 |Ancestry=>RetainedSelection.chain links (map descriptor rs) end.
Fixpoint decide (ok:guard->bool) rs gs := match gs with []=>Retained rs | g::rest=>if ok g then decide ok rs rest else Refused (failed g) end.
Definition finish links minimum rs := match rev rs with []=>Refused NoRoot|tip::_=>decide (acceptable links minimum rs tip) rs guards end.
Definition scan links minimum ep eb op ob := match keep ep eb,keep op ob with Some even,Some odd=>finish links minimum (order version (even++odd))|_,_=>Refused Ambiguous end.
Lemma finish_retained links floor pre tip out : finish links floor (pre++[tip])=Retained out <->
 out=pre++[tip] /\ floor<=version tip /\ length (pre++[tip])<=3 /\ (length (pre++[tip])=1 -> version tip=1) /\ RetainedSelection.chain links (map descriptor (pre++[tip]))=true.
Proof. unfold finish;rewrite rev_app_distr;cbn [rev app guards decide acceptable];unfold history,history_with;destruct (Nat.leb_spec floor (version tip)),(Nat.leb_spec (length (pre++[tip])) 3),(Nat.eqb_spec (length (pre++[tip])) 1),(Nat.eqb_spec (version tip) 1),(RetainedSelection.chain _ _) eqn:C;cbn;split;intros;try discriminate;intuition congruence || lia. Qed.
Theorem scan_retained links floor ep eb op ob pre tip : scan links floor ep eb op ob=Retained (pre++[tip]) -> exists even odd,
 keep ep eb=Some even /\ keep op ob=Some odd /\ Permutation (even++odd) (pre++[tip]) /\ floor<=version tip /\ RetainedSelection.chain links (map descriptor (pre++[tip]))=true.
Proof. unfold scan;destruct (keep ep eb) as [even|] eqn:E,(keep op ob) as [odd|] eqn:O;try discriminate;remember (order version (even++odd)) as sorted eqn:T.
 destruct (rev sorted) as [|r rest] eqn:R;apply (f_equal (@rev _)) in R;rewrite rev_involutive in R;rewrite R in T |- *;cbn [rev] in *;[discriminate|]. rewrite finish_retained;intros (Eq&F&N&G&C);rewrite <-Eq in T;assert (tip=r) by (eapply app_inj_tail;exact Eq);subst r. exists even,odd;rewrite <-Eq in C;repeat split;auto;rewrite T;apply ordered. Qed.
Definition newly o r := match o with RootPublication.Unchanged|RootPublication.Zeroed=>RootCatalog.Blank|RootPublication.Torn=>RootCatalog.Damaged|RootPublication.Whole=>RootCatalog.Present r end.
Definition pair cut r := match cut with RootPublication.AtBackup o=>(RootCatalog.Blank,newly o r) |RootPublication.AtPrimary o=>(newly o r,RootCatalog.Present r) |RootPublication.Acknowledged=>(RootCatalog.Present r,RootCatalog.Present r) end.
Definition at_floor floor g rs := if floor<=?g then Retained rs else Refused BelowFloor.
Definition first links floor cut r := let '(p,b):=pair cut r in scan links floor RootCatalog.Blank RootCatalog.Blank p b.
Definition second links floor cut r s := let '(p,b):=pair cut s in scan links floor p b (RootCatalog.Present r) (RootCatalog.Present r).
Lemma singleton links floor r : version r=1 -> finish links floor [r]=at_floor floor 1 [r].
Proof. intro H;cbn [finish rev app guards decide acceptable history length map RetainedSelection.chain];rewrite H;unfold at_floor;destruct (floor<=?1);reflexivity. Qed.
Lemma two links floor r s : version s=2 -> RetainedSelection.adjacent links (descriptor r) (descriptor s)=true -> finish links floor [r;s]=at_floor floor 2 [r;s].
Proof. intros H A;cbn [finish rev app guards decide acceptable history length map RetainedSelection.chain];rewrite H,A;unfold at_floor;destruct (floor<=?2);reflexivity. Qed.
Theorem genesis_cut links floor t po bo r : version r=1 -> let cut:=LabelReview.cut_at t po bo in first links floor cut r=
 match cut with RootPublication.AtBackup RootPublication.Torn=>Refused Ambiguous |RootPublication.AtBackup RootPublication.Unchanged|RootPublication.AtBackup RootPublication.Zeroed=>Refused NoRoot|_=>at_floor floor 1 [r] end.
Proof. intro G;generalize (LabelReview.cut_at t po bo);intros [[]|[]|];unfold first,scan;cbn [pair newly];rewrite ?VolumeCut.same;try apply singleton;auto. Qed.
Theorem second_cut links floor t po bo r s : version r=1 -> version s=2 -> RetainedSelection.adjacent links (descriptor r) (descriptor s)=true ->
 let cut:=LabelReview.cut_at t po bo in second links floor cut r s=match cut with RootPublication.AtBackup RootPublication.Torn=>Refused Ambiguous
 |RootPublication.AtBackup RootPublication.Unchanged|RootPublication.AtBackup RootPublication.Zeroed=>at_floor floor 1 [r]|_=>at_floor floor 2 [r;s] end.
Proof. intros G H L;generalize (LabelReview.cut_at t po bo);intros [[]|[]|];unfold second,scan;cbn [pair newly];rewrite ?VolumeCut.same;try apply singleton;auto;
 change (finish links floor (insert version [s] r)=at_floor floor 2 [r;s]);rewrite insert_cons,G,H;cbn;now apply two. Qed.
(* Connect the ordinary rotating case to the actual gathering and ordering
   pass. Its earlier permutation and ancestry premises now follow from scan. *)
Definition rotate links floor (even_target:bool) a b current := let s:=RootCatalog.Present current in
 if even_target then scan links floor a b s s else scan links floor s s a b.
Theorem ordinary_tip links floor even_target prior current new t po bo a b pre tip : let c:=LabelReview.cut_at t po bo in
 version prior+1=version current -> version current+1=version new -> VolumeCut.target prior new c=(a,b) ->
 rotate links floor even_target a b current=Retained (pre++[tip]) -> tip=VolumeCut.survivor prior current new c.
Proof. intros c A B T;unfold rotate;destruct even_target;intro OK;destruct (scan_retained _ _ _ _ _ _ _ _ OK) as (es&os&E&O&P&F&C).
 - rewrite VolumeCut.same in O;injection O as <-;eapply VolumeCut.exact_tip;try eassumption;apply (Permutation_trans (Permutation_cons_append es current) P).
 - rewrite VolumeCut.same in E;injection E as <-;eapply VolumeCut.exact_tip;eassumption. Qed.
