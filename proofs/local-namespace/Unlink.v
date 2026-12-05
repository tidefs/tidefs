(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require HardLink LastLink.
Import ListNotations.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N)
 (id name:list N) (n:N) (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y})
 (eqv:forall x y:CrashFileView.view,{x=y}+{x<>y}) (place:FilesystemTrace.placement) (file:CrashFileView.view).
Local Abbreviation part := (FileBirth.part_at hash disk ctx size id).
Local Abbreviation names p := (FileBirth.names (FileBirth.ds p)).
Local Abbreviation lookup := (FileBirth.lookup id).
Local Abbreviation whole := (FileEditBytes.whole hash disk ctx size).
Local Abbreviation alias := (HardLink.alias hash disk ctx size id name n eqp eqv place file).
Definition cut a b : option (option (list N) * list N) :=
 match FileBirth.named name (names b) with Some _=>None|None=>
 match HardLink.src n (names b) with
 | Some _=>match alias b a with Some(s,bs)=>Some(Some s,bs)|_=>None end
 | None=>if FileBirth.insert name n (names b) (names a) (FileBirth.ir b) (FileBirth.ir a) then
   match lookup name a with Some e=>if (CrashFileView.inode e=?n)%N && FileEditReceipt.observed hash disk ctx size eqp eqv place file e then option_map (fun bs=>(None,bs)) (whole e) else None|_=>None end else None end end.
Lemma missing a b which bs : cut a b=Some(which,bs) -> lookup name b=None.
Proof. unfold cut;destruct (FileBirth.named name (names b)) eqn:B;try discriminate;intros _;rewrite HardLink.lookup_bindings;unfold HardLink.from_bindings;now rewrite B. Qed.
Lemma retained a b s bs : cut a b=Some(Some s,bs) -> exists e,lookup name a=Some e /\ lookup s b=Some e /\ CrashFileView.inode e=n /\ whole e=Some bs /\ forall q,q<>name -> lookup q a=lookup q b.
Proof. unfold cut;destruct (FileBirth.named _ _);try discriminate;destruct (HardLink.src _ _) as [src|].
 - destruct (alias b a) as [[q bytes]|] eqn:A;try discriminate;intros [= -> ->];apply HardLink.aliases in A as (e&S&_&E&K&W&O);exists e;repeat split;auto;intros q Q;symmetry;auto.
 - destruct (FileBirth.insert _ _ _ _ _ _);try discriminate;destruct (lookup name a) as [e|];try discriminate;destruct (_ && _);try discriminate;destruct (whole e);discriminate. Qed.
Lemma detached a b bs : cut a b=Some(None,bs) -> FileEditScope.find_inode n (FileBirth.ir b)=None /\ FileBirth.ir b=filter (FileEditScope.other n) (FileBirth.ir a) /\ HardLink.src n (names b)=None /\ (forall q,q<>name -> FileBirth.named q (names b)=FileBirth.named q (names a)) /\ exists e,lookup name a=Some e /\ CrashFileView.inode e=n /\ FileEditReceipt.observed hash disk ctx size eqp eqv place file e=true /\ whole e=Some bs.
Proof. unfold cut;destruct (FileBirth.named _ _);try discriminate;destruct (HardLink.src _ _) as [src|] eqn:S;[destruct (alias b a) as [[q v]|];discriminate|]. destruct (FileBirth.insert _ _ _ _ _ _) eqn:I,(lookup name a) as [e|] eqn:E;try discriminate;destruct (_ && _) eqn:G;try discriminate;destruct (whole e) eqn:W;try discriminate;intros [= <-];apply andb_true_iff in G as [K V];apply N.eqb_eq in K;pose proof (FileBirth.unchanged _ _ _ _ _ _ I) as [O _];apply FileBirth.insertion in I as (_&_&_&A&B);repeat split;auto;exists e;auto. Qed.
(* Existing handles are not recreated from the successor directory. The victim
   row disappears but a handle that pinned this placement keeps its read view. *)
Theorem last_pin {H:Type} (v:@LastLink.view N FilesystemTrace.placement H) h a b bs : cut a b=Some(None,bs) -> LastLink.pins v h=Some place ->
 let next:=LastLink.prune N.eq_dec (LastLink.eviction N.eq_dec (Some n) (map snd (names b))) v in LastLink.durable next n=None /\ LastLink.pins next h=Some place /\ exists e,lookup name a=Some e /\ FileEditReceipt.observed hash disk ctx size eqp eqv place file e=true /\ whole e=Some bs.
Proof. intros C Pin;apply detached in C as (_&_&S&_&e&E&_&V&W);assert (Not:~In n (map snd (names b))). { intros I;apply in_map_iff in I as [[q i] [Eq I]];cbn in Eq;subst i;unfold HardLink.src in S;apply find_none with (x:=(q,n)) in S;auto;cbn in S;now rewrite N.eqb_refl in S. } assert (F:LastLink.scan N.eq_dec n (map snd (names b))=false) by (destruct (LastLink.scan _ _ _) eqn:A;auto;apply LastLink.scan_exact in A;contradiction). cbn [LastLink.eviction];rewrite F;cbn [LastLink.choose LastLink.prune LastLink.durable LastLink.pins LastLink.cut];destruct (N.eq_dec n n);[split;auto;split;auto;exists e;auto|contradiction]. Qed.
Definition check old tip := if VolumePeers.peers hash disk size ctx id (RootCatalog.roots old) (RootCatalog.roots tip) then match part old,part tip with Some a,Some b=>cut a b|_,_=>None end else None.
Lemma stages old tip w bs : check old tip=Some(w,bs) -> exists a b,part old=Some a /\ part tip=Some b /\ cut a b=Some(w,bs).
Proof. unfold check;destruct (VolumePeers.peers _ _ _ _ _ _ _),(part old) as [a|],(part tip) as [b|];try discriminate;eauto. Qed.
Theorem no_labels old tip : (forall p,part tip=Some p -> lookup name p<>None) -> (match check old tip with None=>[]|_=>[tt] end)=[].
Proof. intro Bad;destruct (check _ _) as [[w bs]|] eqn:C;auto;apply stages in C as (a&b&_&B&C);exfalso;eapply Bad;[exact B|eapply missing;exact C]. Qed.
Variables (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y}) (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation valid := (PoolTrace.validate hash disk ctx size LinkedRows.gate eqp eqk eqc).
Local Abbreviation owned := (TakeoverReceipt.owner hash disk ctx size LinkedRows.gate eqp eqk eqc (fun _=>true) links (VolumeCut.version tip) even p b x y old roots stamp cursor).
Definition receipt := match owned with Some _=>check old tip|_=>None end.
Theorem acknowledged w bs : VolumeCut.version old<VolumeCut.version tip -> receipt=Some(w,bs) -> TakeoverReceipt.mirror p b=Some old /\ TakeoverReceipt.mirror x y=Some tip /\ Frontier.read_root hash disk ctx size roots=Some cursor /\ exists v,SelectedFile.recover hash disk ctx size valid [old;tip]=Some v /\ SelectedFile.edge hash disk ctx size v id name=None /\ forall s,w=Some s -> forall off count,SelectedFile.read hash disk ctx size valid [old;tip] (RootHeader.generation (RootCatalog.head tip)) id s off count=Some(SparseRead.slice off count bs).
Proof. intro G;unfold receipt;destruct owned as [es|] eqn:O;try discriminate;intro C;apply stages in C as (a&d&A&T&C);pose proof O as L;apply (TakeoverReceipt.owner_graph _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in L as (Cat&Fr&_);apply (TakeoverReceipt.owner_exact _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in O as (P&Q&_&R);apply TakeoverGraph.reviewed_catalog in R as (v&R&Source&_&_&_&->);repeat split;auto;exists v;repeat split;auto.
 - rewrite (FileBirth.resolved _ _ _ _ _ _ _ _ _ Source Cat T);eapply missing;exact C.
 - intros s -> off count;apply retained in C as (e&_&S&_&W&_);unfold SelectedFile.read;rewrite R,Source,N.leb_refl,(FileBirth.resolved _ _ _ _ _ _ _ _ _ Source Cat T),S;now apply FileEditBytes.whole_range. Qed.
Theorem peers w bytes es fs : receipt=Some(w,bytes) -> RootCatalog.load hash disk size ctx (RootCatalog.roots old)=Some es -> RootCatalog.load hash disk size ctx roots=Some fs -> forall peer,peer<>id -> Catalog.lookup peer es=Catalog.lookup peer fs.
Proof. unfold receipt,check;destruct owned;try discriminate;destruct (VolumePeers.peers _ _ _ _ _ _ _) eqn:P;try discriminate;intros _;eapply VolumePeers.peer_roots;exact P. Qed.
End Medium.
