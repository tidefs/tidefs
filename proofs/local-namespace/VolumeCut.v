(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Bool.Bool Sorting.Permutation Lia.
Require RootPublication WriterSchedule LabelReview RetainedSelection RootCatalog RootHeader RootSector VolumePublication VolumeRange SelectedFile VolumeMapWrite Row Frame.
Import ListNotations.
(* The precondition for an established rotating volume: both earlier labels
   were mirrored, the next record really succeeds them, and the untouched
   parity remains intact. No digest injectivity or globally unique tokens. *)
Definition version r := RetainedSelection.gen (RootCatalog.describe RootSector.token r).
Definition persist o prior new := match o with RootPublication.Unchanged=>RootCatalog.Present prior | RootPublication.Zeroed=>RootCatalog.Blank
 | RootPublication.Torn=>RootCatalog.Damaged | RootPublication.Whole=>RootCatalog.Present new end.
Definition target prior new cut := match cut with
 |RootPublication.AtBackup o=>(RootCatalog.Present prior,persist o prior new)
 |RootPublication.AtPrimary o=>(persist o prior new,RootCatalog.Present new)
 |RootPublication.Acknowledged=>(RootCatalog.Present new,RootCatalog.Present new) end.
Definition new_visible cut := match cut with RootPublication.AtBackup RootPublication.Whole=>true |RootPublication.AtBackup _=>false |_=>true end.
Definition survivor (prior current new:RootCatalog.record) cut := if new_visible cut then new else current.
Definition rotated (prior new:RootCatalog.record) cut := match cut with
 |RootPublication.AtBackup RootPublication.Whole|RootPublication.AtPrimary RootPublication.Unchanged=>[prior;new]
 |RootPublication.AtBackup _=>[prior]|_=>[new] end.
Local Abbreviation keep := (RootCatalog.retain RootSector.token).
Lemma same r : keep (RootCatalog.Present r) (RootCatalog.Present r)=Some [r].
Proof. unfold RootCatalog.retain;cbn [RootCatalog.eval RootCatalog.project RetainedSelection.policy RetainedSelection.shape_of RetainedSelection.question];now rewrite !Nat.eqb_refl. Qed.
Lemma rotate_two prior new : version prior+2=version new -> keep (RootCatalog.Present prior) (RootCatalog.Present new)=Some [prior;new].
Proof. intro A;unfold RootCatalog.retain;cbn [RootCatalog.eval RootCatalog.project RetainedSelection.policy RetainedSelection.shape_of RetainedSelection.question];fold (version prior) (version new);assert (Ne:(version prior=?version new)=false) by (apply Nat.eqb_neq;lia);rewrite Ne,A,Nat.eqb_refl;reflexivity. Qed.
Lemma retained prior new cut : version prior+2=version new -> let '(a,b):=target prior new cut in keep a b=Some (rotated prior new cut).
Proof. intro A;destruct cut as [[]|[]|];cbn [rotated target persist];auto using same,rotate_two. Qed.
Definition peak xs := RetainedSelection.peak (map (RootCatalog.describe RootSector.token) xs).
Lemma peak_rotated prior current new cut : version prior+1=version current -> version current+1=version new ->
 peak (current::rotated prior new cut)=version (survivor prior current new cut).
Proof. intros A B;destruct cut as [[]|[]|];cbn [survivor new_visible rotated peak map RetainedSelection.peak fold_right];fold (version prior) (version current) (version new);lia. Qed.
Theorem exact_tip prior current new t po bo a b xs pre tip links : let c:=LabelReview.cut_at t po bo in
 version prior+1=version current -> version current+1=version new -> target prior new c=(a,b) -> keep a b=Some xs ->
 Permutation (current::xs) (pre++[tip]) -> RetainedSelection.chain links (map (RootCatalog.describe RootSector.token) (pre++[tip]))=true ->
 tip=survivor prior current new c.
Proof. intros c A B T K P C;pose proof (retained prior new c ltac:(lia)) as R;rewrite T,K in R;injection R as ->.
 pose proof (Permutation_map (RootCatalog.describe RootSector.token) P) as MP;pose proof (RetainedSelection.peak_permutation _ _ MP) as E.
 rewrite map_app in E,C;cbn [map] in E,C;rewrite (RetainedSelection.chain_tip links _ _ C) in E;change (peak (current::rotated prior new c)=version tip) in E;
 rewrite (peak_rotated _ _ _ _ A B) in E.
 assert (I:In tip (current::rotated prior new c)) by (eapply Permutation_in;[exact (Permutation_sym P)|apply in_or_app;now right;left]).
 destruct c as [[]|[]|];cbn [rotated survivor new_visible In] in *;intuition (subst;congruence || exfalso;lia). Qed.
(* The permutation here is the contract of Rust sort_by_key; the chain is
   the enforced ancestry check. No assumption says which record sorts last.
   Check that a valid chain exists at every cut (no vacuous refusal). *)
Lemma admitted_chain prior current new cut links :
 RetainedSelection.adjacent links (RootCatalog.describe RootSector.token prior) (RootCatalog.describe RootSector.token current)=true ->
 RetainedSelection.adjacent links (RootCatalog.describe RootSector.token current) (RootCatalog.describe RootSector.token new)=true ->
 exists pre, Permutation (current::rotated prior new cut) (pre++[survivor prior current new cut]) /\
 RetainedSelection.chain links (map (RootCatalog.describe RootSector.token) (pre++[survivor prior current new cut]))=true.
Proof. intros A B;destruct cut as [[]|[]|];cbn [rotated survivor new_visible];first [exists [prior;current];split;[apply perm_swap|cbn [app map RetainedSelection.chain];now rewrite A,B]|exists [prior];split;[apply perm_swap|cbn [app map RetainedSelection.chain];now rewrite A]|exists [current];split;[reflexivity|cbn [app map RetainedSelection.chain];now rewrite B]]. Qed.
Section Volume.
Context {S:Type} (hash:Frame.hash_fn) (disk:Frame.disk) (size:N) (ctx:RootHeader.context)
 (validate:option S->RootCatalog.record->list Catalog.envelope->option S).
Theorem interrupted_range eqe prior current new t po bo a b xs pre tip links v next id cap cache us page pos input q before : let c:=LabelReview.cut_at t po bo in
 version prior+1=version current -> version current+1=version new -> target prior new c=(a,b) -> keep a b=Some xs ->
 Permutation (current::xs) (pre++[tip]) -> RetainedSelection.chain links (map (RootCatalog.describe RootSector.token) (pre++[tip]))=true ->
 Forall (fun x=>Row.fits (VolumeMapWrite.row x)) cache -> VolumePublication.preview eqe hash disk size next ctx (RootCatalog.roots new) id cap cache us=true ->
 SelectedFile.recover hash disk ctx size validate (pre++[tip])=Some v -> 0<page -> pos+length input<=N.to_nat cap -> pos<=q<pos+length input -> VolumeRange.plan before page (N.to_nat cap) pos input=Some us ->
 SelectedFile.source v=survivor prior current new c /\ (new_visible c=true -> option_map (fun bytes=>nth (q mod page) bytes 0%N) (VolumePublication.observed hash disk size ctx v id (q/page))=Some (nth (q-pos) input 0%N)).
Proof. intros c A B T K P C Fit Preview Recover Pg Bound Q Plan;pose proof (exact_tip _ _ _ _ _ _ _ _ _ _ _ _ A B T K P C) as E;fold c in E;split.
 - destruct (SelectedFile.last_view _ _ _ _ _ _ _ _ Recover) as [-> _];exact E.
 - intro Visible;unfold survivor in E;rewrite Visible in E;subst tip;eapply VolumePublication.selected_range;eassumption. Qed.
End Volume.
