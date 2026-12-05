(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Sorting.Permutation.
Require RootCatalog RootHeader RootReferences RootSector RetainedSelection RootPublication Frame Catalog Leaf NamespacePath CrashFileView Row.
Import ListNotations.
Section Reader.
Context {S:Type}.
Variables (hash:Frame.hash_fn) (raw:Frame.disk) (c:RootHeader.context) (size:N).
(* The validator may reject any retained graph. Prior state is available to
   check allocations; it cannot supply the exposed root or catalog instead. *)
Variable validate : option S -> RootCatalog.record -> list Catalog.envelope -> option S.
Record view := V {state:S; source:RootCatalog.record; entries:list Catalog.envelope}.
Definition visit prev r es := option_map (fun s=>V s r es) (validate (option_map state prev) r es).
Definition load := RootCatalog.checked_visit hash raw size c visit.
Definition recover rs := RootCatalog.walk load None rs.
Definition revision r := RootReferences.revision (RootCatalog.get (RootCatalog.roots r) RootCatalog.Cat).
Definition edge v id name := match Catalog.lookup id (entries v) with | Some e=>match NamespacePath.fs_link (revision (source v)) e with
 | Some root=>NamespacePath.resolve hash raw (RootCatalog.who c) size id root name | None=>None end | None=>None end.
Definition read rs floor id name off n := match recover rs with Some v =>
 if (floor<=?RootHeader.generation (RootCatalog.head (source v)))%N then
 match edge v id name with Some e=>CrashFileView.observe hash (RootCatalog.who c) size raw e off n | None=>None end
 else None | None=>None end.
Lemma last_view pre tip v : recover (pre++[tip])=Some v -> source v=tip /\ RootCatalog.load hash raw size c (RootCatalog.roots tip)=Some (entries v).
Proof. intro H; apply RootCatalog.walk_last in H as [prev Vst]. unfold load,RootCatalog.checked_visit in Vst.
 destruct (RootCatalog.load _ _ _ _ _) as [es|] eqn:C; try discriminate. unfold visit in Vst; destruct (validate _ _ _) as [s|]; intros; inversion Vst; auto. Qed.
Lemma stop_before_tip pre bad post : (forall prev,load prev bad=None) -> forall prev,RootCatalog.walk load prev (pre++bad::post)=None.
Proof. intro Fail; induction pre as [|r pre IH];intro prev;cbn [app RootCatalog.walk]; [now rewrite Fail|destruct (load prev r);auto]. Qed.
Theorem bad_retained_refuses pre bad post floor id name off n :
 (RootCatalog.load hash raw size c (RootCatalog.roots bad)=None \/ (forall s es,validate s bad es=None)) ->
 read (pre++bad::post) floor id name off n=None.
Proof. intro H; unfold read,recover; rewrite stop_before_tip; [reflexivity|]. intro prev; unfold load,RootCatalog.checked_visit,visit;
 destruct H as [Cat|Bad]; [rewrite Cat|destruct (RootCatalog.load _ _ _ _ _); [rewrite Bad|]]; reflexivity. Qed.
Theorem no_previous_name pre tip v id name floor off n : recover (pre++[tip])=Some v -> edge v id name=None ->
 read (pre++[tip]) floor id name off n=None.
Proof. intros R E; unfold read; rewrite R; destruct (N.leb _ _); [now rewrite E|reflexivity]. Qed.
Theorem sector_named_read seal ep eb op ob e1 e2 o1 o2 even odd pre tip links floor id name off n result :
 RootHeader.sized c -> Frame.layout size ->
 RootCatalog.observed seal c size 0%N e1 ep -> RootCatalog.observed seal c size 0%N e2 eb ->
 RootCatalog.observed seal c size 1%N o1 op -> RootCatalog.observed seal c size 1%N o2 ob ->
 RootCatalog.retain RootSector.token ep eb=Some even -> RootCatalog.retain RootSector.token op ob=Some odd ->
 Permutation (even++odd) (pre++[tip]) -> RetainedSelection.chain links (map (RootCatalog.describe RootSector.token) (pre++[tip]))=true ->
 read (pre++[tip]) floor id name off n=Some result ->
 let disk:=RetainedSelection.projected_disk (RootCatalog.project RootSector.token ep) (RootCatalog.project RootSector.token eb)
 (RootCatalog.project RootSector.token op) (RootCatalog.project RootSector.token ob) in
 let row:=RootCatalog.get (RootCatalog.roots tip) RootCatalog.Cat in
 RootPublication.select disk=Some (N.to_nat (RootHeader.generation (RootCatalog.head tip))) /\
 (floor<=RootHeader.generation (RootCatalog.head tip))%N /\ exists parity sector im bytes e,
 In (parity,sector) [(0%N,e1);(0%N,e2);(1%N,o1);(1%N,o2)] /\ sector=RootSector.serialize seal c (RootCatalog.head tip) (RootCatalog.roots tip) /\
 raw (RootReferences.addr row)=Some im /\ im=Frame.image (RootCatalog.key c RootCatalog.Cat (revision tip)) bytes /\
 hash im=RootCatalog.nums (RootReferences.digest row) /\
 NamespacePath.selected hash raw (RootCatalog.who c) size bytes (RootCatalog.nums (RootHeader.pool c)) (revision tip) id name=Some e /\
 CrashFileView.observe hash (RootCatalog.who c) size raw e off n=Some result.
Proof. intros Sz Layout E1 E2 O1 O2 E O P C; unfold read; destruct (recover _) as [v|] eqn:R;try discriminate.
 destruct (N.leb _ _) eqn:F;try discriminate; apply N.leb_le in F. destruct (edge _ _ _) as [e|] eqn:File;try discriminate.
 intro Read. destruct (RootCatalog.selected_catalog seal hash raw c size _ _ _ _ _ _ _ _ _ _ _ _ links visit v Sz Layout E1 E2 O1 O2 E O P C R)
 as [Sel (par&sec&im&b&es&prev&Slot&Sector&Raw&Img&Digest&Len&Scan&Accepted)].
 unfold visit in Accepted; destruct (validate _ _ _) as [s|];try discriminate;inversion Accepted;subst v.
 split;[exact Sel|]. split;[exact F|]. exists par,sec,im,b,e. repeat split;try assumption.
 unfold NamespacePath.selected; rewrite Scan; exact File. Qed.
End Reader.
