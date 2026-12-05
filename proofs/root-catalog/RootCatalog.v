(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.Byte List PeanoNat NArith Lia Sorting.Permutation.
Require RootHeader RootReferences RootSector RetainedSelection Frame Catalog Row Leaf Recovery Resize RootPublication.
Import ListNotations.
Definition nums := map Byte.to_N.
Inductive role := Cat | Alloc | Life.
Definition roles := [Cat;Alloc;Life].
Definition tag r := match r with Cat=>1 | Alloc=>2 | Life=>3 end%N.
Definition object r := [84;73;68;69;58;80;79;79;76;58;118;49;0;0;0;tag r]%N.
Definition get rs r := match r with Cat=>RootReferences.catalog rs | Alloc=>RootReferences.allocator rs | Life=>RootReferences.lifecycle rs end.
Definition who c := Frame.M (nums (RootHeader.pool c)) (nums (RootHeader.member c)).
Definition key c r rev := Frame.K Frame.Metadata (object r) rev 0 (nums (RootHeader.pool c)).
Definition bind c rs role := let x:=get rs role in Frame.Ref (key c role (RootReferences.revision x))
 (N.to_nat (RootReferences.payload x)) (nums (RootReferences.digest x)).
Lemma binding_typed c rs r : RootHeader.sized c -> RootReferences.typed3 rs -> Frame.typed (Frame.identity (bind c rs r)).
Proof. intros (P&M&C) (A&B&D). assert (T:RootReferences.typed (get rs r)) by (destruct r;assumption).
 destruct T as [_ [W _]]. unfold bind,Frame.typed,key; cbn [Frame.identity Frame.owner Frame.object Frame.version Frame.ordinal].
 split; [unfold nums;now rewrite length_map|]. split;[reflexivity|]. split;[exact W|reflexivity]. Qed.
Definition read_cat hash raw size c rs := Frame.read_frame hash raw (who c) size (who c) 1 (RootReferences.addr (get rs Cat)) (bind c rs Cat).
Definition load hash raw size c rs := match read_cat hash raw size c rs with Some bytes=>
 Catalog.recover_catalog Leaf.format1_payload (nums (RootHeader.pool c)) bytes | None=>None end.
Theorem sector_catalog_exact seal hash raw c size parity sector h rs stamp es :
 RootHeader.sized c -> length sector=4096 -> Frame.layout size ->
 RootSector.classify seal c (size-Frame.label)%N parity sector=RootSector.Valid h rs stamp ->
 load hash raw size c rs=Some es -> let row:=get rs Cat in exists image bytes,
 sector=RootSector.serialize seal c h rs /\ raw (RootReferences.addr row)=Some image /\
 image=Frame.image (key c Cat (RootReferences.revision row)) bytes /\
 hash image=nums (RootReferences.digest row) /\ length bytes=N.to_nat (RootReferences.payload row) /\
 Catalog.recover_catalog Leaf.format1_payload (nums (RootHeader.pool c)) bytes=Some es.
Proof. intros S L Y K. apply (RootSector.sector_exact _ _ _ _ _ _ _ _ S L) in K as [[_ [T _]] [Eq _]]. unfold load.
 destruct (read_cat _ _ _ _ _) as [b|] eqn:R;try discriminate. intro E. unfold read_cat in R.
 apply (Frame.member_read_exact _ _ _ _ _ _ _ _ _ Y (binding_typed _ _ _ S T)) in R.
 destruct R as (_&_&_&_&_&im&H&Len&_&Img&D). exists im,b;repeat split;assumption. Qed.

(* Fallible retained-root visitation. A successful visit may carry arbitrary
   graph state (including the old catalog); it may not change which root is
   visited next. Errors cannot return the last successfully verified view. *)
Section Visits.
Context {R A:Type} (visit:option A -> R -> option A).
Fixpoint walk (prev:option A) (xs:list R) := match xs with []=>prev | r::tl=>
 match visit prev r with None=>None | Some v=>walk (Some v) tl end end.
Lemma walk_last prev pre tip out : walk prev (pre++[tip])=Some out -> exists before, visit before tip=Some out.
Proof. revert prev; induction pre; intros prev H; cbn [app walk] in H.
 - destruct (visit prev tip) eqn:E;try discriminate. exists prev;congruence.
 - destruct (visit prev a);try discriminate. eapply IHpre;exact H. Qed.
Lemma walk_refusal prev pre tip : (forall before, visit before tip=None) -> walk prev (pre++[tip])=None.
Proof. intros Fail; destruct (walk prev (pre++[tip])) eqn:E;auto. apply walk_last in E as [b E];rewrite Fail in E;discriminate. Qed.
End Visits.

(* Preserve actual sectors/roots, not just digest tokens, across the two
   pair selections. Equal generations and checksums choose the primary as
   specified; no assumption that a digest is injective. *)
Record record := Rec { head:RootHeader.header; roots:RootReferences.roots; stamp:RootHeader.octets }.
Inductive slot := Blank | Damaged | Present (r:record).
Definition describe (token:RootHeader.octets->nat) r := RetainedSelection.Desc
 (Nat.pred (N.to_nat (RootHeader.generation (head r)))) (token (stamp r)) (token (RootHeader.parent (head r))).
Definition project token s := match s with Blank=>RetainedSelection.EmptySlot | Damaged=>RetainedSelection.BadSlot
 | Present r=>RetainedSelection.Good (describe token r) end.
Definition keep (k:RetainedSelection.keep) a b := match k,a,b with
 | RetainedSelection.Neither,_,_=>Some [] | RetainedSelection.LeftOnly,Present r,_ | RetainedSelection.RightOnly,_,Present r=>Some [r]
 | RetainedSelection.Both,Present r,Present s=>Some [r;s] | _,_,_=>None end.
Fixpoint eval token rule a b := match rule with RetainedSelection.Yield k=>keep k a b | RetainedSelection.Branch cond yes no=>
 if RetainedSelection.question cond (project token a) (project token b) then eval token yes a b else eval token no a b end.
Definition retain token a b := eval token (RetainedSelection.policy (RetainedSelection.shape_of (project token a))
 (RetainedSelection.shape_of (project token b))) a b.
Lemma projected token rule a b : option_map (map (describe token)) (eval token rule a b) =
 RetainedSelection.run rule (project token a) (project token b).
Proof. induction rule as [k|t l IH r IH'];cbn [eval RetainedSelection.run];[destruct k,a,b;reflexivity|].
 destruct (RetainedSelection.question _ _ _);assumption. Qed.
Lemma sources token rule a b xs r : eval token rule a b=Some xs -> In r xs -> a=Present r \/ b=Present r.
Proof. induction rule as [k|t l IH r' IH'];cbn [eval].
 - destruct k,a,b;cbn [keep];try discriminate;intros [= <-];simpl;intuition congruence.
 - destruct (RetainedSelection.question _ _ _);assumption. Qed.
Theorem retained_tip token ep eb op ob even odd pre tip links :
 retain token ep eb=Some even -> retain token op ob=Some odd -> Permutation (even++odd) (pre++[tip]) ->
 RetainedSelection.chain links (map (describe token) (pre++[tip]))=true ->
 RootPublication.select (RetainedSelection.projected_disk (project token ep) (project token eb) (project token op) (project token ob))=
 Some (RetainedSelection.gen (describe token tip)) /\ In (Present tip) [ep;eb;op;ob].
Proof. intros E O P C. split.
 - assert (Pj:forall a b xs, retain token a b=Some xs ->
   RetainedSelection.retain (project token a) (project token b)=Some (map (describe token) xs)).
   { intros a b xs H. unfold RetainedSelection.retain;rewrite <-projected. unfold retain in H;rewrite H;reflexivity. }
   eapply (RetainedSelection.concrete_selection_refines _ _ _ _ (map (describe token) even) (map (describe token) odd) (map (describe token) pre) _ links); [apply Pj;exact E|apply Pj;exact O| |now rewrite map_app in C].
   pose proof (Permutation_map (describe token) P) as H; now rewrite !map_app in H.
 - assert (I:In tip (even++odd)) by (eapply Permutation_in; [apply Permutation_sym;exact P|apply in_or_app;right;simpl;auto]).
   apply in_app_or in I as [I|I]; [apply (sources _ _ _ _ _ _ E) in I|apply (sources _ _ _ _ _ _ O) in I];simpl;tauto.
Qed.

Definition inspect v := match v with RootSector.Stop RootSector.Vacant=>Some Blank
 | RootSector.Stop RootSector.Damaged=>Some Damaged | RootSector.Stop RootSector.Invalid=>None
 | RootSector.Valid h rs tag=>Some (Present (Rec h rs tag)) end.
Lemma observation_agrees v : option_map (project RootSector.token) (inspect v)=RootSector.observation v.
Proof. destruct v as [[]|]; reflexivity. Qed.
Definition observed seal c size parity bytes s := length bytes=4096 /\ inspect (RootSector.classify seal c (size-Frame.label)%N parity bytes)=Some s.
Definition origin seal c size pairs r := exists parity bytes, In (parity,bytes) pairs /\ length bytes=4096 /\
 RootSector.classify seal c (size-Frame.label)%N parity bytes=RootSector.Valid (head r) (roots r) (stamp r).
Lemma present_origin seal c size p b pairs r : observed seal c size p b (Present r) -> In (p,b) pairs -> origin seal c size pairs r.
Proof. intros [L O] I. exists p,b; split;auto;split;auto. unfold inspect in O. destruct (RootSector.classify _ _ _ _ _) as [[]|];try discriminate;injection O as <-;reflexivity. Qed.
Definition checked_visit {A:Type} hash raw size c (validate:option A->record->list Catalog.envelope->option A) prev r :=
 match load hash raw size c (roots r) with None=>None | Some es=>validate prev r es end.
Theorem selected_catalog {A:Type} seal hash raw c size ep eb op ob e1 e2 o1 o2 even odd pre tip links
 (validate:option A->record->list Catalog.envelope->option A) out : RootHeader.sized c -> Frame.layout size ->
 observed seal c size 0%N e1 ep -> observed seal c size 0%N e2 eb -> observed seal c size 1%N o1 op -> observed seal c size 1%N o2 ob ->
 retain RootSector.token ep eb=Some even -> retain RootSector.token op ob=Some odd -> Permutation (even++odd) (pre++[tip]) ->
 RetainedSelection.chain links (map (describe RootSector.token) (pre++[tip]))=true ->
 walk (checked_visit hash raw size c validate) None (pre++[tip])=Some out ->
 RootPublication.select (RetainedSelection.projected_disk (project RootSector.token ep) (project RootSector.token eb) (project RootSector.token op) (project RootSector.token ob))=Some (N.to_nat (RootHeader.generation (head tip))) /\
 exists parity sector im bytes es previous, In (parity,sector) [(0%N,e1);(0%N,e2);(1%N,o1);(1%N,o2)] /\
 sector=RootSector.serialize seal c (head tip) (roots tip) /\ let row:=get (roots tip) Cat in
 raw (RootReferences.addr row)=Some im /\ im=Frame.image (key c Cat (RootReferences.revision row)) bytes /\
 hash im=nums (RootReferences.digest row) /\ length bytes=N.to_nat (RootReferences.payload row) /\
 Catalog.recover_catalog Leaf.format1_payload (nums (RootHeader.pool c)) bytes=Some es /\ validate previous tip es=Some out.
Proof. intros S L A1 A2 A3 A4 E O P C W. destruct (retained_tip _ _ _ _ _ _ _ _ _ _ E O P C) as [G I].
 assert (Orig:origin seal c size [(0%N,e1);(0%N,e2);(1%N,o1);(1%N,o2)] tip).
 { destruct I as [E1|[E2|[E3|[E4|[]]]]].
   - subst ep; eapply (present_origin _ _ _ _ _ _ _ A1); simpl;auto.
   - subst eb; eapply (present_origin _ _ _ _ _ _ _ A2); simpl;auto.
   - subst op; eapply (present_origin _ _ _ _ _ _ _ A3); simpl;auto.
   - subst ob; eapply (present_origin _ _ _ _ _ _ _ A4); simpl;auto. }
 destruct Orig as (parity&sec&InSec&Len&K). pose proof (RootSector.accepted_generation _ _ _ _ _ _ _ _ S Len K) as Gen.
 split;[now rewrite <-Gen|]. apply walk_last in W as [prev V]. unfold checked_visit in V.
 destruct (load hash raw size c (roots tip)) as [es|] eqn:Load;try discriminate.
 destruct (sector_catalog_exact _ _ _ _ _ _ _ _ _ _ _ S Len L K Load) as (im&bytes&Sec&Read&Img&D&N&Cat).
 exists parity,sec,im,bytes,es,prev;repeat split;assumption. Qed.
Corollary no_fallback {A:Type} hash raw size c (validate:option A->record->list Catalog.envelope->option A) pre tip :
 load hash raw size c (roots tip)=None -> walk (checked_visit hash raw size c validate) None (pre++[tip])=None.
Proof. intro F;apply walk_refusal;intro prev;unfold checked_visit;now rewrite F. Qed.

(* The child map's upper revision is the catalog frame's revision, which may
   be older than the descriptor generation after a metadata-only takeover. *)
Definition recover_volume hash raw size c rs dataset := match load hash raw size c rs with
 | Some es=>Catalog.recover_selected (Frame.member_fetch hash raw (who c) size)
 (RootReferences.revision (get rs Cat)) dataset es | None=>None end.
Theorem root_volume_resize seal hash raw c size parity sector h rs stamp es e rows w :
 RootHeader.sized c -> length sector=4096 -> Frame.layout size ->
 RootSector.classify seal c (size-Frame.label)%N parity sector=RootSector.Valid h rs stamp ->
 load hash raw size c rs=Some es -> In e es -> recover_volume hash raw size c rs (Catalog.dataset e)=Some rows ->
 exists im bytes link, sector=RootSector.serialize seal c h rs /\ raw (RootReferences.addr (get rs Cat))=Some im /\
 im=Frame.image (key c Cat (RootReferences.revision (get rs Cat))) bytes /\
 Catalog.volume_link (RootReferences.revision (get rs Cat)) e=Some link /\ Frame.owner_at raw (Row.offset link)=Some (Catalog.dataset e) /\
 (Resize.step (N.to_nat Catalog.max_payload) (N.to_nat (Catalog.capacity e)) w (Recovery.last_entry rows)=Resize.Refuse <->
 Resize.crosses (N.to_nat Catalog.max_payload) w (Recovery.entries rows)).
Proof. intros S L Y K E I. unfold recover_volume;rewrite E;intro V.
 destruct (sector_catalog_exact _ _ _ _ _ _ _ _ _ _ _ S L Y K E) as (im&bytes&Sec&Read&Img&D&N&Cat).
 destruct (Frame.catalog_member_owner _ _ _ _ _ _ _ _ _ _ _ Cat I V) as (link&Link&Owner).
 destruct (Catalog.catalog_to_resize _ _ _ _ _ _ _ _ w Cat I V) as (x&b&X&F&Law).
 exists im,bytes,link;repeat split; tauto. Qed.
