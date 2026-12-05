(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool Arith.PeanoNat.
Require RootCatalog RootHeader TakeoverReceipt VolumeCut SelectedFile Frame Frontier PoolTrace Catalog NamespacePath LinkedRows CrashFileView Row EditPreflight EditReuse InodeWriter FilesystemTrace.
Import ListNotations.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (size:N) (ctx:RootHeader.context).
Local Abbreviation m := (RootCatalog.who ctx).
Local Abbreviation load := (RootCatalog.load hash disk size ctx).
Local Abbreviation tables := (NamespacePath.tables hash disk m size).
Local Abbreviation rows := (NamespacePath.leaf_rows hash disk m size).
Local Abbreviation view := (CrashFileView.descriptor hash m size disk).
Definition inode id n dir tab := match rows id NamespacePath.Directory dir, rows id NamespacePath.Inodes tab with
 |Some ds,Some xs=>if LinkedRows.gate (Row.revision dir) ds xs then option_map (NamespacePath.edge id (Row.revision tab)) (find (fun x=>(NamespacePath.ino x=?n)%N) xs) else None|_,_=>None end.
Theorem named_inode id n dir tab e : inode id n dir tab=Some e -> exists ds xs name row,rows id NamespacePath.Directory dir=Some ds /\ rows id NamespacePath.Inodes tab=Some xs /\ In name ds /\ NamespacePath.birth name=n /\ In row xs /\ NamespacePath.ino row=n /\ (forall r,In r xs -> NamespacePath.ino r=n -> r=row) /\ e=NamespacePath.edge id (Row.revision tab) row.
Proof. unfold inode;destruct (rows id NamespacePath.Directory dir) as [ds|] eqn:D,(rows id NamespacePath.Inodes tab) as [xs|] eqn:T;try discriminate;destruct (LinkedRows.gate _ _ _) eqn:G;try discriminate;destruct (find _ _) as [r|] eqn:R;try discriminate;intros [= <-];apply find_some in R as [I K];apply N.eqb_eq in K;apply LinkedRows.linked_exact in G as (U&_&Has);destruct (Has _ I) as (nm&J&B);exists ds,xs,nm,r;repeat split;auto;try congruence;intros r' I' Eq;eapply LinkedRows.unique_key;eauto;congruence. Qed.
Definition select tip id n := match load (RootCatalog.roots tip) with None=>None|Some es=>match Catalog.lookup id es with None=>None|Some env=>match NamespacePath.fs_link (SelectedFile.revision tip) env with None=>None|Some manifest=>match tables id manifest with Some(dir,tab)=>inode id n dir tab|_=>None end end end end.
Lemma selected_inode tip id n e : select tip id n=Some e -> exists es env manifest dir tab,load (RootCatalog.roots tip)=Some es /\ Catalog.lookup id es=Some env /\ NamespacePath.fs_link (SelectedFile.revision tip) env=Some manifest /\ tables id manifest=Some(dir,tab) /\ inode id n dir tab=Some e.
Proof. unfold select;destruct (load _) as [es|] eqn:L;try discriminate;destruct (Catalog.lookup _ _) as [env|] eqn:E;try discriminate;destruct (NamespacePath.fs_link _ _) as [r|] eqn:M;try discriminate;destruct (tables _ _) as [[dir tab]|] eqn:T;try discriminate;intro I;eauto 10. Qed.
Variable eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}.
Variable eqv:forall x y:CrashFileView.view,{x=y}+{x<>y}.
Definition matches e place cached := match CrashFileView.root_ref e,view e with Some(k,r),Some v=>if eqp (FilesystemTrace.root e k r) place then if eqv v cached then true else false else false|_,_=>false end.
Lemma matches_exact e place cached : matches e place cached=true <-> (exists k r,CrashFileView.root_ref e=Some(k,r) /\ FilesystemTrace.root e k r=place) /\ view e=Some cached.
Proof. unfold matches;destruct (CrashFileView.root_ref e) as [[k r]|] eqn:R; [|split;[discriminate|intros [(k&r&H&_) _];discriminate]]. destruct (view e) as [v|];[|intuition discriminate]. destruct (eqp (FilesystemTrace.root e k r) place) as [P|P],(eqv v cached) as [V|V];split;try discriminate;try (intros [(k'&r'&E&X) H];injection E as <- <-;congruence). intros _;split;[exists k,r;auto|congruence]. Qed.
Variables (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N) (id:list N) (n:N) (place:FilesystemTrace.placement) (cached:CrashFileView.view).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation scan := (TakeoverReceipt.gather links (VolumeCut.version tip) even p b x y).
Definition source := match scan with GenesisScan.Retained _=> TakeoverReceipt.pair_ok p b old && TakeoverReceipt.pair_ok x y tip && PoolTrace.life hash disk ctx size roots && (match Frontier.read_root hash disk ctx size roots with Some f=>(f=?cursor)%N|None=>false end) && (match select tip id n with Some e=>matches e place cached|None=>false end)|_=>false end.
Theorem authorised : VolumeCut.version old<VolumeCut.version tip -> source=true -> scan=GenesisScan.Retained [old;tip] /\ TakeoverReceipt.mirror p b=Some old /\ TakeoverReceipt.mirror x y=Some tip /\ PoolTrace.life hash disk ctx size roots=true /\ Frontier.read_root hash disk ctx size roots=Some cursor /\ exists e,select tip id n=Some e /\ (exists k r,CrashFileView.root_ref e=Some(k,r) /\ FilesystemTrace.root e k r=place) /\ view e=Some cached.
Proof. intro G;unfold source;destruct scan as [err|rs] eqn:S;try discriminate;rewrite !andb_true_iff;intros [[[[P Q] Life] F] E];pose proof (TakeoverReceipt.gathered _ _ _ _ _ _ _ _ _ _ G P Q S) as Scan;apply TakeoverReceipt.pair_ok_exact in P,Q;destruct (Frontier.read_root _ _ _ _ _) as [f|];try discriminate;apply N.eqb_eq in F;subst f;destruct (select _ _ _) as [e|] eqn:I;try discriminate;apply matches_exact in E;repeat split;auto;try congruence;exists e;auto. Qed.
Variables (allocated verified:nat->bool) (next:nat->option EditReuse.staging).
Definition run indices := if source then EditPreflight.run allocated verified next indices else [].
Theorem publish_exact indices : In EditPreflight.Publish (run indices) <-> source=true /\ forall i,In i indices -> allocated i=true -> next i<>Some EditReuse.Retain -> verified i=true.
Proof. unfold run;destruct source;[rewrite EditPreflight.preflight_admits_exactly;tauto|cbn;intuition discriminate]. Qed.
Theorem bad_source_no_append indices : (forall e,select tip id n=Some e -> matches e place cached=false) -> run indices=[].
Proof. intro Bad;unfold run;destruct source eqn:S;auto;unfold source in S;destruct scan;try discriminate;apply andb_true_iff in S as [_ H];destruct (select _ _ _) as [e|] eqn:E;try discriminate;specialize (Bad e eq_refl);congruence. Qed.
End Medium.
