(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require ScopeProjection FileEditScope FileEditBytes FileEditReceipt VolumePeers LinkedRows SelectedFile.
Import ListNotations.
Definition binding := (list N*N)%type.
Definition names ds : list binding := map (fun d=>(NamespacePath.raw_name d,NamespacePath.birth d)) ds.
Definition named (name:list N) (ds:list binding) := find (fun d=>Frame.equal (fst d) name) ds.
Definition rest (name:list N) (ds:list binding) := filter (fun d=>negb (Frame.equal (fst d) name)) ds.
Definition eqbind (x y:binding) : {x=y}+{x<>y}.
Proof. decide equality;[apply N.eq_dec|apply list_eq_dec,N.eq_dec]. Defined.
Definition insert name n a b ai bi := match named name a,named name b,FileEditScope.find_inode n ai with None,Some (_,k),None=>
 (k=?n)%N && (if list_eq_dec eqbind a (rest name b) then true else false) && (if list_eq_dec (list_eq_dec N.eq_dec) ai (filter (FileEditScope.other n) bi) then true else false)|_,_,_=>false end.
Lemma insertion name n a b ai bi : insert name n a b ai bi=true -> named name a=None /\ (exists x,named name b=Some(x,n)) /\ a=rest name b /\ FileEditScope.find_inode n ai=None /\ ai=filter (FileEditScope.other n) bi.
Proof. unfold insert;destruct (named name a),(named name b) as [[x k]|],(FileEditScope.find_inode n ai);try discriminate;rewrite !andb_true_iff,N.eqb_eq;destruct (list_eq_dec eqbind _ _),(list_eq_dec (list_eq_dec N.eq_dec) _ _);intuition congruence || (subst;eauto). Qed.
Lemma other_name name q ds : q<>name -> named q (rest name ds)=named q ds.
Proof. intro Ne;apply (ScopeProjection.projected_lookup (@fst (list N) N) Frame.equal (fun a b H=>proj1 (Frame.equal_true a b) H) (fun k=>negb (Frame.equal k name))). apply negb_true_iff;destruct (Frame.equal q name) eqn:E;auto;apply Frame.equal_true in E;congruence. Qed.
Theorem unchanged name n a b ai bi : insert name n a b ai bi=true -> (forall q,q<>name -> named q a=named q b) /\ forall k,k<>n -> FileEditScope.find_inode k ai=FileEditScope.find_inode k bi.
Proof. intros H;apply insertion in H as (_&_&->&_&->);split;auto using other_name,FileEditScope.find_other. Qed.
Record part := Part { dr:Row.row; tab:Row.row; ds:list (list N); ir:list (list N) }.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N) (id name:list N) (input:list N).
Local Abbreviation m := (RootCatalog.who ctx).
Local Abbreviation load := (RootCatalog.load hash disk size ctx).
Local Abbreviation tables := (NamespacePath.tables hash disk m size).
Local Abbreviation rows := (NamespacePath.leaf_rows hash disk m size).
Definition part_at r := match load (RootCatalog.roots r) with Some es=>match Catalog.lookup id es with Some env=>match NamespacePath.fs_link (SelectedFile.revision r) env with Some root=>match tables id root with Some(dir,t)=>match rows id NamespacePath.Directory dir,rows id NamespacePath.Inodes t with Some d,Some i=>if LinkedRows.gate (Row.revision dir) d i then Some(Part dir t d i) else None|_,_=>None end|_=>None end|_=>None end|_=>None end|_=>None end.
Definition lookup p := NamespacePath.lookup id (Row.revision (tab p)) name (ds p) (ir p).
Lemma resolved {S} (v:@SelectedFile.view S) r p : SelectedFile.source v=r -> load (RootCatalog.roots r)=Some(SelectedFile.entries v) -> part_at r=Some p -> SelectedFile.edge hash disk ctx size v id name=lookup p.
Proof. intros R L;unfold part_at,SelectedFile.edge,NamespacePath.resolve;rewrite R,L;destruct (Catalog.lookup _ _) as [e|];try discriminate;destruct (NamespacePath.fs_link _ _) as [root|];try discriminate;destruct (tables _ _) as [[d i]|];try discriminate;destruct (rows _ _ d) as [ds|];try discriminate;destruct (rows _ _ i) as [ir|];try discriminate;destruct (LinkedRows.gate _ _ _);try discriminate;now intros [= <-]. Qed.
Variables (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}) (eqv:forall x y:CrashFileView.view,{x=y}+{x<>y}) (place:FilesystemTrace.placement) (fresh:CrashFileView.view).
Definition file n p := match lookup p with Some e=>(CrashFileView.inode e=?n)%N && FileEditReceipt.observed hash disk ctx size eqp eqv place fresh e && match FileEditBytes.whole hash disk ctx size e with Some bs=>Frame.equal bs input|_=>false end|_=>false end.
Definition check old tip := let n:=RootHeader.generation (RootCatalog.head tip) in VolumePeers.peers hash disk size ctx id (RootCatalog.roots old) (RootCatalog.roots tip) && match part_at old,part_at tip with Some a,Some b=>insert name n (names (ds a)) (names (ds b)) (ir a) (ir b) && file n b|_,_=>false end.
Lemma checked old tip : check old tip=true -> let n:=RootHeader.generation (RootCatalog.head tip) in exists a b e,part_at old=Some a /\ part_at tip=Some b /\ insert name n (names (ds a)) (names (ds b)) (ir a) (ir b)=true /\ lookup b=Some e /\ CrashFileView.inode e=n /\ FileEditReceipt.observed hash disk ctx size eqp eqv place fresh e=true /\ FileEditBytes.whole hash disk ctx size e=Some input.
Proof. cbv zeta;unfold check;rewrite andb_true_iff;intros [_ H];destruct (part_at old) as [a|],(part_at tip) as [b|];try discriminate;apply andb_true_iff in H as [I F];unfold file in F;destruct (lookup b) as [e|] eqn:E;try discriminate;repeat rewrite andb_true_iff in F;destruct F as [[K V] W];apply N.eqb_eq in K;destruct (FileEditBytes.whole _ _ _ _ e) as [bs|] eqn:B;try discriminate;apply Frame.equal_true in W;subst;exists a,b,e;auto 10. Qed.
Theorem no_labels old tip : (forall p e,part_at tip=Some p -> lookup p=Some e -> FileEditBytes.whole hash disk ctx size e<>Some input) -> (if check old tip then [tt] else [])=[].
Proof. intro Bad;destruct (check _ _) eqn:C;auto;apply checked in C as (a&b&e&_&T&_&E&_&_&W);exfalso;eapply Bad;eassumption. Qed.
Variables (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y}) (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation valid := (PoolTrace.validate hash disk ctx size LinkedRows.gate eqp eqk eqc).
Local Abbreviation owned := (TakeoverReceipt.owner hash disk ctx size LinkedRows.gate eqp eqk eqc (fun _=>true) links (VolumeCut.version tip) even p b x y old roots stamp cursor).
Definition receipt := match owned with Some _=>check old tip|_=>false end.
Theorem acknowledged : VolumeCut.version old<VolumeCut.version tip -> receipt=true -> TakeoverReceipt.mirror p b=Some old /\ TakeoverReceipt.mirror x y=Some tip /\ Frontier.read_root hash disk ctx size roots=Some cursor /\ exists v e,SelectedFile.recover hash disk ctx size valid [old;tip]=Some v /\ SelectedFile.edge hash disk ctx size v id name=Some e /\ CrashFileView.inode e=RootHeader.generation (RootCatalog.head tip) /\ forall off count,SelectedFile.read hash disk ctx size valid [old;tip] (RootHeader.generation (RootCatalog.head tip)) id name off count=Some(SparseRead.slice off count input).
Proof. intro G;unfold receipt;destruct owned as [es|] eqn:O;try discriminate;intro C;apply checked in C as (a&d&e&_&T&_&E&N&_&W);pose proof O as L;apply (TakeoverReceipt.owner_graph _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in L as (Cat&F&_);apply (TakeoverReceipt.owner_exact _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in O as (P&Q&_&R);apply TakeoverGraph.reviewed_catalog in R as (v&R&Source&_&_&_&->);assert (K:SelectedFile.edge hash disk ctx size v id name=Some e) by (rewrite (resolved _ _ _ Source Cat T);exact E);repeat split;auto;exists v,e;repeat split;auto;intros;unfold SelectedFile.read;rewrite R,Source,N.leb_refl,K;now apply FileEditBytes.whole_range. Qed.
(* The returned file is not the whole operation: the same receipt must
   preserve every prior name/inode lookup outside the two newly added keys. *)
Theorem other_rows : receipt=true -> exists a b,part_at old=Some a /\ part_at tip=Some b /\
 (forall q,q<>name -> named q (names(ds a))=named q (names(ds b))) /\
 (forall k,k<>RootHeader.generation(RootCatalog.head tip) -> FileEditScope.find_inode k (ir a)=FileEditScope.find_inode k (ir b)).
Proof. unfold receipt;destruct owned;try discriminate;intro C;apply checked in C as (src&dst&e&A&B&Insert&_);apply unchanged in Insert;exists src,dst;tauto. Qed.
Theorem peers es fs : receipt=true -> load (RootCatalog.roots old)=Some es -> load roots=Some fs -> forall peer,peer<>id -> Catalog.lookup peer es=Catalog.lookup peer fs.
Proof. unfold receipt;destruct owned;try discriminate;unfold check;rewrite andb_true_iff;intros [H _];eapply VolumePeers.peer_roots;exact H. Qed.
End Medium.
