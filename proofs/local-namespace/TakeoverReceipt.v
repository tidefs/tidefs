(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Bool.Bool Lia.
Require HeldRoot RootCatalog RootHeader RootReferences RootSector SelectedRepair RepairReview GenesisScan VolumeCut RetainedSelection TakeoverGraph SelectedFile FilesystemTrace Frame Catalog Frontier PoolTrace.
Import ListNotations.
Definition mirror p b := match p,b with RootCatalog.Present a,RootCatalog.Present z=>if SelectedRepair.eqr a z then Some a else None |_,_=>None end.
Lemma mirror_exact p b r : mirror p b=Some r <-> p=RootCatalog.Present r /\ b=RootCatalog.Present r.
Proof. destruct p as [| |a],b as [| |z];try solve [split;[discriminate|intuition discriminate]];cbn [mirror];destruct (SelectedRepair.eqr a z) eqn:E;[apply SelectedRepair.equality in E;subst;intuition congruence|]. split;[discriminate|intros [[= ->] [= ->]];rewrite (proj2 (SelectedRepair.equality _ _) eq_refl) in E;discriminate]. Qed.
Lemma mirror_bytes seal ctx size parity raw1 raw2 s1 s2 r : RootHeader.sized ctx -> RootCatalog.observed seal ctx size parity raw1 s1 -> RootCatalog.observed seal ctx size parity raw2 s2 -> mirror s1 s2=Some r ->
 raw1=SelectedRepair.image seal ctx r /\ raw2=SelectedRepair.image seal ctx r /\ RootCatalog.stamp r=seal (RootSector.payload ctx (RootCatalog.head r) (RootCatalog.roots r)).
Proof. intros C A B E;apply mirror_exact in E as [-> ->]. pose proof (proj2 (SelectedRepair.exact_record r _) eq_refl) as X;destruct (SelectedRepair.source_bytes _ _ _ _ _ _ _ C A X);destruct (SelectedRepair.source_bytes _ _ _ _ _ _ _ C B X);auto. Qed.
Definition successor old roots stamp := RootCatalog.Rec (RootHeader.Header (N.succ (RootHeader.generation (RootCatalog.head old))) (RootCatalog.stamp old)) roots stamp.
Definition joined {B} (both:B->B->B) (prior next:B) := both prior next.
Definition pair_ok p b r := match mirror p b with Some x=>SelectedRepair.eqr x r |None=>false end.
Lemma pair_ok_exact p b r : pair_ok p b r=true <-> mirror p b=Some r.
Proof. unfold pair_ok;destruct (mirror p b);[rewrite SelectedRepair.equality;intuition congruence|intuition discriminate]. Qed.
Definition gather links floor prior_even p b x y := if prior_even:bool then GenesisScan.scan links floor p b x y else GenesisScan.scan links floor x y p b.
Lemma gathered links floor prior_even old new p b x y rs : VolumeCut.version old<VolumeCut.version new -> pair_ok p b old=true -> pair_ok x y new=true -> gather links floor prior_even p b x y=GenesisScan.Retained rs -> rs=[old;new].
Proof. intros Order P Q;apply pair_ok_exact,mirror_exact in P as [-> ->];apply pair_ok_exact,mirror_exact in Q as [-> ->];unfold gather,GenesisScan.scan;destruct prior_even;rewrite !VolumeCut.same;unfold GenesisScan.order;cbn [app fold_left];repeat match goal with |-context [GenesisScan.insert ?f [] ?z]=>change (GenesisScan.insert f [] z) with [z] end;rewrite GenesisScan.insert_cons;match goal with |-context [?x <? ?y]=>destruct (Nat.ltb_spec x y);try lia end;change (GenesisScan.finish links floor ([old]++[new])=GenesisScan.Retained rs -> rs=[old;new]);rewrite GenesisScan.finish_retained;tauto. Qed.
(* The scan exposes its two mirrored records by generation parity. Lift the
   generic held-pair test to the primary/backup slots for this publication. *)
Definition by_parity old p b x y (r:RootCatalog.record) :=
 if Bool.eqb (N.even (RootHeader.generation (RootCatalog.head r))) (N.even (RootHeader.generation (RootCatalog.head old))) then mirror p b else mirror x y.
Theorem held_successor old roots stamp p b x y rs : let tip:=successor old roots stamp in
 HeldRoot.held_pair SelectedRepair.eqr (by_parity old p b x y) (fun prev=>RootCatalog.Rec
   (RootHeader.Header (RootHeader.generation (RootCatalog.head tip)) (RootCatalog.stamp prev)) roots stamp) rs=Some(old,tip) <->
 rs=[old;tip] /\ pair_ok p b old=true /\ pair_ok x y tip=true.
Proof. cbn zeta;rewrite (HeldRoot.held_exact _ SelectedRepair.equality), !pair_ok_exact.
 unfold by_parity,successor;cbn [RootCatalog.head RootHeader.generation];rewrite N.even_succ,<-N.negb_even.
 destruct (N.even (RootHeader.generation (RootCatalog.head old)));cbn;tauto. Qed.
Section Receipt.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (c:RootHeader.context) (size:N)
 (rows:N->list (list N)->list (list N)->bool) (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y})
 (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y}) (admit:list Catalog.envelope->bool).
Local Abbreviation graph := (TakeoverGraph.review hash disk c size rows eqp eqk eqc admit).
Definition held_view links floor prior_even p b x y old roots stamp cursor := let new:=successor old roots stamp in
 match gather links floor prior_even p b x y with GenesisScan.Retained rs=>if joined andb (pair_ok p b old) (pair_ok x y new) then TakeoverGraph.read_view hash disk c size rows eqp eqk eqc new (Some old) cursor rs else None|_=>None end.
Definition owner links floor even p b x y old roots stamp cursor :=
 match held_view links floor even p b x y old roots stamp cursor with
 |Some v=>if admit (SelectedFile.entries v) then Some (SelectedFile.entries v) else None |None=>None end.
Lemma held_source links floor even p b x y old roots stamp cursor v :
 held_view links floor even p b x y old roots stamp cursor=Some v -> SelectedFile.source v=successor old roots stamp.
Proof. unfold held_view;destruct (gather _ _ _ _ _ _ _);try discriminate.
 destruct (joined _ _ _);try discriminate;intro V;apply TakeoverGraph.view_exact in V;tauto. Qed.
Lemma held_mirrors links floor even p b x y old roots stamp cursor v :
 held_view links floor even p b x y old roots stamp cursor=Some v ->
 mirror p b=Some old /\ mirror x y=Some (successor old roots stamp).
Proof. unfold held_view;destruct (gather _ _ _ _ _ _ _);try discriminate.
 unfold joined;destruct (_ && _) eqn:J;try discriminate;intro _H.
 apply Bool.andb_true_iff in J as [P T];split;now apply pair_ok_exact. Qed.
Lemma owner_unfold links floor prior_even p b x y old roots stamp cursor : owner links floor prior_even p b x y old roots stamp cursor = let new:=successor old roots stamp in
 match gather links floor prior_even p b x y with GenesisScan.Retained rs=>if joined andb (pair_ok p b old) (pair_ok x y new) then graph new (Some old) cursor rs else None|_=>None end.
Proof. unfold owner,held_view;destruct (gather _ _ _ _ _ _ _);[|destruct (joined _ _ _)];reflexivity. Qed.
Theorem owner_exact links floor even p b x y old roots stamp cursor es : let new:=successor old roots stamp in VolumeCut.version old<VolumeCut.version new ->
 owner links floor even p b x y old roots stamp cursor=Some es <-> mirror p b=Some old /\ mirror x y=Some new /\ gather links floor even p b x y=GenesisScan.Retained [old;new] /\ graph new (Some old) cursor [old;new]=Some es.
Proof. intros new G;rewrite owner_unfold;fold new;destruct (gather _ _ _ _ _ _ _) as [err|rs] eqn:S;[intuition discriminate|];unfold joined;destruct (_ && _) eqn:J;[apply Bool.andb_true_iff in J as [P Q];pose proof (gathered _ _ _ _ _ _ _ _ _ _ G P Q S) as ->;rewrite <-!pair_ok_exact,P,Q;intuition|split;[discriminate|intros (P&Q&_);apply pair_ok_exact in P,Q;rewrite P,Q in J;discriminate]]. Qed.
Theorem owner_graph links floor even p b x y old roots stamp cursor es : let new:=successor old roots stamp in VolumeCut.version old<VolumeCut.version new ->
 owner links floor even p b x y old roots stamp cursor=Some es -> RootCatalog.load hash disk size c roots=Some es /\ Frontier.read_root hash disk c size roots=Some cursor /\
 forall e,In e es -> exists ps,PoolTrace.entry hash disk c size rows (SelectedFile.revision new) e=Some ps.
Proof. intros new G H;apply (owner_exact _ _ _ _ _ _ _ _ _ _ _ _ G) in H as (_&_&_&R);pose proof R as V;apply TakeoverGraph.reviewed_catalog in R as (v&Rec&Tip&P&F&A&E);change (graph new (Some old) cursor ([old]++[new])=Some es) in V;apply TakeoverGraph.every_rechecked in V as (_&C&All);auto. Qed.
End Receipt.
Lemma successor_later old roots stamp : (0<RootHeader.generation (RootCatalog.head old))%N -> VolumeCut.version old<VolumeCut.version (successor old roots stamp).
Proof. unfold VolumeCut.version,RootCatalog.describe,successor;cbn [RetainedSelection.gen RootCatalog.head RootHeader.generation];rewrite N2Nat.inj_succ;unfold RetainedSelection.gen;cbn [RetainedSelection.index Nat.pred];intros G;assert (0<N.to_nat (RootHeader.generation (RootCatalog.head old))) by lia;lia. Qed.
