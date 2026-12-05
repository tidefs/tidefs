(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require FilesystemTrace NamespacePath LiveGraph RootCatalog RootHeader RootReferences SelectedFile Frame Leaf Catalog Row Frontier.
Import ListNotations.
Import FilesystemTrace.

(* Pair each catalog entry with its complete placement sequence. Keep the
   order and multiplicity, not only the set of addresses. *)
Fixpoint collect {A B} (f:A->option B) xs := match xs with []=>Some [] | x::rest=>match f x,collect f rest with
 | Some b,Some bs=>Some (b::bs) | _,_=>None end end.
Lemma collect_exact {A B} (f:A->option B) xs ys : collect f xs=Some ys <-> Forall2 (fun x y=>f x=Some y) xs ys.
Proof. revert ys;induction xs as [|x xs IH];intros ys;cbn [collect].
 - split;[intros [= <-];constructor|intro H;inversion H;reflexivity].
 - split;[destruct (f x) eqn:E;try discriminate;destruct (collect f xs) eqn:T;try discriminate; intros [= <-];constructor;[exact E|apply IH; reflexivity]|].
   intro H;inversion H;subst;match goal with H1:f x=_,H2:Forall2 _ _ _ |- _=>apply IH in H2;rewrite H1,H2;reflexivity end. Qed.
Lemma every_occurrence {A B} (f:A->option B) xs ys x : collect f xs=Some ys -> In x xs -> exists y,In y ys /\ f x=Some y.
Proof. rewrite collect_exact;intros H;induction H;[contradiction|intros [<-|I];[exists y;auto using in_eq|destruct (IHForall2 I) as (q&At&V);exists q;auto using in_cons]]. Qed.

Inductive dataset_role := Filesystem | Volume.
Definition code t := match t with Filesystem=>1%N | Volume=>Catalog.volume_tag end.
Definition supported := [Filesystem;Volume].
Definition classify tag := find (fun t=>(code t=?tag)%N) supported.
Definition link t := match t with Filesystem=>NamespacePath.fs_link | Volume=>Catalog.volume_link end.
Definition raw_name := [84;73;68;69;58;86;79;76;58;82;65;87;58;118;49;0]%N.
Definition volume_place id ty r := let k:=match ty with Frame.Metadata=>Frame.map_key (Catalog.Q id Catalog.VolumeMap r)
 | Frame.Data=>Frame.K Frame.Data raw_name (Row.revision r) (Row.ordinal r) id end in
 at_ref r (Frame.Ref k (N.to_nat (Row.payload_len r)) (Row.digest r)).
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (c:RootHeader.context) (size:N)
 (admit_rows:N->list (list N)->list (list N)->bool).
Local Abbreviation read := (fetch hash disk (RootCatalog.who c) size).
Local Abbreviation examine := (dry hash disk (RootCatalog.who c) size).
Definition chunks id rs := map (volume_place id Frame.Data) rs.
Definition verify p := match read p with Some _=>true | None=>false end.
Definition volume id capacity r := let manifest:=volume_place id Frame.Metadata r in match read manifest with None=>None |Some b=>
 match Leaf.recover Leaf.format1_payload (Row.C None (Row.revision r) capacity Catalog.max_payload) b with None=>None | Some rs=>
 let ps:=chunks id rs in if forallb verify ps then Some (manifest::ps) else None end end.
Lemma volume_exact id cap r ps : volume id cap r=Some ps <-> exists b rs,
 read (volume_place id Frame.Metadata r)=Some b /\ Leaf.recover Leaf.format1_payload (Row.C None (Row.revision r) cap Catalog.max_payload) b=Some rs /\
 ps=volume_place id Frame.Metadata r::chunks id rs /\ forall row, In row rs -> exists bytes,read (volume_place id Frame.Data row)=Some bytes.
Proof. unfold volume;split.
 - destruct (read _) as [b|] eqn:M;try discriminate;destruct (Leaf.recover _ _ _) as [rs|] eqn:R;try discriminate.
   destruct (forallb _ _) eqn:C;try discriminate;intros [= <-];exists b,rs;repeat split;auto.
   intros row I;rewrite forallb_forall in C;specialize (C _ (in_map _ _ _ I));unfold verify in C;destruct (read (volume_place id Frame.Data row)) eqn:B;[eauto|discriminate].
 - intros (b&rs&->&->&->&good). assert (C:forallb verify (chunks id rs)=true).
   { apply forallb_forall;intros p I;apply in_map_iff in I as [row [<- I]];destruct (good row I) as [bytes B]; unfold verify;now rewrite B. }
   now rewrite C. Qed.
Definition entry parent e := match classify (Catalog.tag e) with None=>None | Some t=>match link t parent e with None=>None |Some r=>
 match t with Filesystem=>option_map snd (examine (tree admit_rows (Catalog.dataset e) r)) |Volume=>volume (Catalog.dataset e) (Catalog.capacity e) r end end end.
Definition direct rs role := P (RootReferences.addr (RootCatalog.get rs role)) 1 (RootCatalog.bind c rs role).
Definition life rs := match read (direct rs RootCatalog.Life) with Some bytes=>match Leaf.decode Leaf.format1_payload 3 16 bytes with Some []=>true | _=>false end | None=>false end.
Definition trace rec es := let rs:=RootCatalog.roots rec in if life rs then
 option_map (fun visits=>map (direct rs) RootCatalog.roles ++ concat visits) (collect (entry (SelectedFile.revision rec)) es) else None.
(* Production streams authenticated rows and updates the allocator immediately.
   Spec first scans their headers, then checks each dataset and its placements.
   The same state is carried across dataset boundaries (aliases do not reset). *)
Section Stream.
Context {S:Type} (admit:S->placement->option S) (pool:list N) (parent:N).
Fixpoint stream previous s rows := match rows with []=>Some ([],s) | b::tl=>match Catalog.admit pool previous b with None=>None | Some e=>
 match entry parent e with None=>None | Some ps=>match fold_visits admit s ps with None=>None | Some next=>
 option_map (fun z=>(e::fst z,snd z)) (stream (Some (Catalog.dataset e)) next tl) end end end end.
Lemma fold_concat s xs ys : fold_visits admit s (xs++ys)=match fold_visits admit s xs with Some next=>fold_visits admit next ys | None=>None end.
Proof. revert s;induction xs;intro s;cbn [app fold_visits];auto;destruct (admit s a);auto. Qed.
Definition staged previous s rows := match Catalog.scan pool previous rows with Some es=>match collect (entry parent) es with
 Some visits=>option_map (fun next=>(es,next)) (fold_visits admit s (concat visits)) | None=>None end | None=>None end.
Theorem stream_exact previous s rows : stream previous s rows=staged previous s rows.
Proof. revert previous s;induction rows as [|b tl IH];intros prev s;[reflexivity|]. unfold staged;cbn [stream Catalog.scan].
 destruct (Catalog.admit pool prev b) as [e|];[|reflexivity].
 destruct (Catalog.scan pool (Some (Catalog.dataset e)) tl) as [es|] eqn:R;
 destruct (entry parent e) as [ps|] eqn:E;cbn [option_map collect];rewrite ?E;
 try destruct (fold_visits admit s ps) as [next|] eqn:A; rewrite ?IH;unfold staged;rewrite ?R;
 try destruct (collect (entry parent) es) as [pvs|] eqn:Vs;cbn [concat];rewrite ?fold_concat,?A;
 try destruct (fold_visits admit next (concat pvs));reflexivity. Qed.
(* The volume reader decodes rows in order and authenticates each one before
   visiting the next. Rejection has no published partial result. *)
Definition chunk_step s p := match admit s p with Some next=>if verify p then Some next else None | None=>None end.
Fixpoint volume_rows id ctx s bs := match bs with []=>Some ([],s) | b::tl=>match Row.decode ctx b with None=>None | Some r=>
 match chunk_step s (volume_place id Frame.Data r) with None=>None | Some next=>
 option_map (fun z=>(r::fst z,snd z)) (volume_rows id (Row.advance ctx r) next tl) end end end.
Lemma volume_rows_exact id ctx s bs : volume_rows id ctx s bs=match Row.read_rows ctx bs with None=>None | Some rs=>
 option_map (fun next=>(rs,next)) (fold_visits chunk_step s (chunks id rs)) end.
Proof. revert ctx s;induction bs as [|b tl IH];intros ctx s;[reflexivity|]. cbn [volume_rows Row.read_rows].
 destruct (Row.decode ctx b) as [r|];[|reflexivity]. destruct (chunk_step s (volume_place id Frame.Data r)) as [next|] eqn:C;rewrite ?IH;
 destruct (Row.read_rows (Row.advance ctx r) tl) as [rs|];cbn [chunks map fold_visits option_map];rewrite ?C;
 unfold chunks;try destruct (fold_visits chunk_step next (map (volume_place id Frame.Data) rs));reflexivity. Qed.
Lemma verify_all ps s : fold_visits chunk_step s ps=if forallb verify ps then fold_visits admit s ps else None.
Proof. revert s;induction ps as [|p ps IH];intro s;[reflexivity|]. cbn [fold_visits forallb];unfold chunk_step at 1;
 destruct (admit s p), (verify p);cbn [andb];rewrite ?IH;try destruct (forallb verify ps);reflexivity. Qed.
End Stream.
Variables (eqp:forall x y:placement,{x=y}+{x<>y}) (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y}).
Definition validate := LiveGraph.validate address identity content eqp eqk eqc hash disk c size trace.
Theorem selected_every_dataset pre tip v : SelectedFile.recover hash disk c size validate (pre++[tip])=Some v ->
 exists limit visits, Frontier.read_root hash disk c size (RootCatalog.roots tip)=Some limit /\
 Forall2 (fun e ps=>entry (SelectedFile.revision tip) e=Some ps) (SelectedFile.entries v) visits /\
 forall p, In p (map (direct (RootCatalog.roots tip)) RootCatalog.roles ++ concat visits) -> (address p<limit)%N /\
 LiveGraph.recorded address identity content (LiveGraph.retained (SelectedFile.state v)) p.
Proof. intros H;apply LiveGraph.recovered_live in H as (prev&lim&xs&F&T&_&All).
 unfold trace in T;destruct (life _) eqn:L;try discriminate;destruct (collect _ _) as [visits|] eqn:E;try discriminate;
 injection T as <-;exists lim,visits;repeat split;auto;[now apply collect_exact| | |];intros;apply All;assumption. Qed.
Theorem unrelated_failure pre bad post es e floor id name off n :
 RootCatalog.load hash disk size c (RootCatalog.roots bad)=Some es -> In e es -> entry (SelectedFile.revision bad) e=None ->
 SelectedFile.read hash disk c size validate (pre++bad::post) floor id name off n=None.
Proof. intros C I E;unfold SelectedFile.read,SelectedFile.recover;rewrite SelectedFile.stop_before_tip; [reflexivity|].
 intro prev;unfold SelectedFile.load,RootCatalog.checked_visit,SelectedFile.visit;rewrite C. unfold validate,LiveGraph.validate,trace.
 assert (X:collect (entry (SelectedFile.revision bad)) es=None).
 { destruct (collect _ _) as [ys|] eqn:H;[|reflexivity]. destruct (every_occurrence _ _ _ _ H I) as (p&_&P);congruence. }
 rewrite X; destruct (life _), (Frontier.read_root _ _ _ _ _);reflexivity. Qed.
End Medium.
