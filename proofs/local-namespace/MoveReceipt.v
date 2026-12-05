(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require Exchange Unlink.
Import ListNotations.
Record object := Object { ino:N; place:FilesystemTrace.placement; file:CrashFileView.view }.
Section Request.
Variables (mode:Rename.mode) (src dst:list N) (source:object) (victim:option object).
Local Abbreviation key := Exchange.key.
Definition expect q a (k:option N) := match key q a,k with None,None=>true|Some u,Some v=>(u=?v)%N|_,_=>false end.
Lemma expected q a k : expect q a k=true <-> key q a=k.
Proof. unfold expect;destruct (key q a),k;try rewrite N.eqb_eq;intuition congruence. Qed.
Definition candidate := option_map ino victim.
Definition moved a b := match Rename.plan mode (Rename.classify N.eq_dec (ino source) candidate) with Rename.Move=>
 expect src a (Some(ino source)) && expect dst a candidate && expect src b None && expect dst b (Some(ino source)) &&
 (if list_eq_dec FileBirth.eqbind (Exchange.apart src dst a) (Exchange.apart src dst b) then true else false)|_=>false end.
Lemma bindings a b : moved a b=true -> Rename.allowed mode (ino source) candidate Rename.Move /\ key src a=Some(ino source) /\ key dst a=candidate /\ key src b=None /\ key dst b=Some(ino source) /\ forall q,q<>src -> q<>dst -> key q a=key q b.
Proof. unfold moved;destruct (Rename.plan _ _) eqn:P;try discriminate;rewrite !andb_true_iff,!expected;intros [[[[A B] C] D] R];destruct (list_eq_dec _ _ _) as [E|];try discriminate;repeat split;auto.
 - apply (proj2 (Rename.plan_exact N.eq_dec _ _ _ _));exact P.
 - intros q S T;apply (f_equal (FileBirth.named q)) in E;unfold Exchange.apart in E;rewrite !FileBirth.other_name in E by auto;unfold key;now rewrite E. Qed.
Theorem refines_stage a b : moved a b=true -> forall q,key q b=Rename.stage (list_eq_dec N.eq_dec) Rename.Move (fun k=>key k a) src dst q.
Proof. intro M;apply bindings in M as (_&A&_&C&D&O);intro q;cbn [Rename.stage];unfold Rename.put;destruct (list_eq_dec N.eq_dec q dst),(list_eq_dec N.eq_dec q src);subst;try congruence;symmetry;auto. Qed.
Local Abbreviation names p := (FileBirth.names (FileBirth.ds p)).
Definition evicted b := match victim with None=>None|Some v=>match HardLink.src (ino v) (names b) with None=>Some (ino v)|Some _=>None end end.
Definition table a b := let eqrows:=list_eq_dec (list_eq_dec N.eq_dec) in match evicted b with
 |Some k=>if eqrows (filter (FileEditScope.other k) (FileBirth.ir a)) (FileBirth.ir b) then true else false
 |None=>if FileEditScope.row_eq (FileBirth.tab a) (FileBirth.tab b) then if eqrows (FileBirth.ir a) (FileBirth.ir b) then true else false else false end.
Lemma found_none k rs : FileEditScope.find_inode k (filter (FileEditScope.other k) rs)=None.
Proof. unfold FileEditScope.find_inode;destruct (find _ _) eqn:F;auto;apply find_some in F as [I E];apply filter_In in I as [_ N];unfold FileEditScope.other in N;rewrite E in N;discriminate. Qed.
Theorem inode_rows a b : table a b=true -> forall k,FileEditScope.find_inode k (FileBirth.ir b)=match evicted b with Some v=>if N.eq_dec k v then None else FileEditScope.find_inode k (FileBirth.ir a)|None=>FileEditScope.find_inode k (FileBirth.ir a) end.
Proof. unfold table;destruct (evicted b) as [v|];[|destruct (FileEditScope.row_eq _ _);try discriminate];destruct (list_eq_dec _ _ _) as [E|];try discriminate;intros _ k;rewrite <-E;auto;destruct (N.eq_dec k v) as [->|Ne];auto using found_none,FileEditScope.find_other. Qed.
Lemma eviction_exact b : evicted b=LastLink.eviction N.eq_dec candidate (map snd (names b)).
Proof. unfold evicted,candidate;destruct victim as [v|];auto;cbn [option_map LastLink.eviction];unfold HardLink.src;destruct (find _ _) as [x|] eqn:F.
 - apply find_some in F as [I E];apply N.eqb_eq in E;assert (In (ino v) (map snd (names b))) by (rewrite <-E;now apply in_map);apply (LastLink.scan_exact N.eq_dec) in H;now rewrite H.
 - destruct (LastLink.scan _ _ _) eqn:S;auto;apply LastLink.scan_exact in S;apply in_map_iff in S as [x [E I]];apply find_none with (x:=x) in F;auto;rewrite E,N.eqb_refl in F;discriminate. Qed.
Theorem live_pins {H D:Type} (v:@LastLink.view N D H) b h : LastLink.pins (LastLink.prune N.eq_dec (evicted b) v) h=LastLink.pins v h.
Proof. reflexivity. Qed.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N) (id:list N)
 (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}) (eqv:forall x y:CrashFileView.view,{x=y}+{x<>y}).
Local Abbreviation part := (FileBirth.part_at hash disk ctx size id).
Local Abbreviation lookup := (FileBirth.lookup id).
Local Abbreviation whole := (FileEditBytes.whole hash disk ctx size).
Definition observed o e := FileEditReceipt.observed hash disk ctx size eqp eqv (place o) (file o) e.
Definition read q p o := match lookup q p with Some e=>if (CrashFileView.inode e=?ino o)%N && observed o e then whole e else None|_=>None end.
Lemma read_exact q p o bs : read q p o=Some bs -> exists e,lookup q p=Some e /\ CrashFileView.inode e=ino o /\ observed o e=true /\ whole e=Some bs.
Proof. unfold read;destruct (lookup _ _) as [e|] eqn:E;try discriminate;destruct (_ && _) eqn:G;try discriminate;apply andb_true_iff in G as [N O];apply N.eqb_eq in N;intro W;exists e;auto. Qed.
Definition victim_ok a := match victim with None=>true|Some o=>match read dst a o with Some _=>true|None=>false end end.
Definition outcome a b := if moved (names a) (names b) && table a b && victim_ok a then match read src a source,read dst b source with Some bs,Some out=>if Frame.equal bs out then Some bs else None|_,_=>None end else None.
Theorem matching a b bs : outcome a b=Some bs -> moved (names a) (names b)=true /\ table a b=true /\ (forall o,victim=Some o -> exists v,read dst a o=Some v) /\ read src a source=Some bs /\ read dst b source=Some bs.
Proof. unfold outcome;destruct (_ && _) eqn:G;try discriminate;repeat rewrite andb_true_iff in G;destruct G as [[M T] V];destruct (read src a source) as [s|] eqn:S,(read dst b source) as [d|] eqn:D;try discriminate;destruct (Frame.equal s d) eqn:E;try discriminate;apply Frame.equal_true in E;intros [= <-];subst d;repeat split;auto;intros o O;unfold victim_ok in V;rewrite O in V;destruct (read dst a o) eqn:U;[eauto|discriminate]. Qed.
Definition check old tip := if VolumePeers.peers hash disk size ctx id (RootCatalog.roots old) (RootCatalog.roots tip) then match part old,part tip with Some a,Some b=>outcome a b|_,_=>None end else None.
Lemma stages old tip bs : check old tip=Some bs -> exists a b,part old=Some a /\ part tip=Some b /\ outcome a b=Some bs.
Proof. unfold check;destruct (VolumePeers.peers _ _ _ _ _ _ _),(part old) as [a|],(part tip) as [b|];try discriminate;eauto. Qed.
Theorem no_labels old tip o : victim=Some o -> (forall a,part old=Some a -> read dst a o=None) -> (match check old tip with None=>[]|_=>[tt] end)=[].
Proof. intros V Bad;destruct (check _ _) eqn:C;auto;apply stages in C as (a&b&A&_&O);apply matching in O as (_&_&F&_);destruct (F o V);rewrite (Bad _ A) in H;discriminate. Qed.
Variables (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y}) (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation valid := (PoolTrace.validate hash disk ctx size LinkedRows.gate eqp eqk eqc).
Local Abbreviation owned := (TakeoverReceipt.owner hash disk ctx size LinkedRows.gate eqp eqk eqc (fun _=>true) links (VolumeCut.version tip) even p b x y old roots stamp cursor).
Definition receipt := match owned with Some _=>check old tip|_=>None end.
Theorem acknowledged bs : VolumeCut.version old<VolumeCut.version tip -> receipt=Some bs -> TakeoverReceipt.mirror p b=Some old /\ TakeoverReceipt.mirror x y=Some tip /\ Frontier.read_root hash disk ctx size roots=Some cursor /\ exists v e,SelectedFile.recover hash disk ctx size valid [old;tip]=Some v /\ SelectedFile.edge hash disk ctx size v id src=None /\ SelectedFile.edge hash disk ctx size v id dst=Some e /\ CrashFileView.inode e=ino source /\ observed source e=true /\ forall off count,SelectedFile.read hash disk ctx size valid [old;tip] (RootHeader.generation (RootCatalog.head tip)) id dst off count=Some(SparseRead.slice off count bs).
Proof. intro G;unfold receipt;destruct owned as [es|] eqn:O;try discriminate;intro C;apply stages in C as (a&d&A&T&C);apply matching in C as (M&_&_&_&D);apply read_exact in D as (e&E&N&V&W);apply bindings in M as (_&_&_&S&_);pose proof O as L;apply (TakeoverReceipt.owner_graph _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in L as (Cat&Fr&_);apply (TakeoverReceipt.owner_exact _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in O as (P&Q&_&R);apply TakeoverGraph.reviewed_catalog in R as (v&R&Source&_&_&_&->);assert (K:SelectedFile.edge hash disk ctx size v id dst=Some e) by (rewrite (FileBirth.resolved _ _ _ _ _ _ _ _ _ Source Cat T);exact E);repeat split;auto;exists v,e;repeat split;auto.
 - rewrite (FileBirth.resolved _ _ _ _ _ _ _ _ _ Source Cat T),HardLink.lookup_bindings;unfold HardLink.from_bindings;unfold key in S;destruct (FileBirth.named src _) as [[q h]|];[discriminate|reflexivity].
 - intros;unfold SelectedFile.read;rewrite R,Source,N.leb_refl,K;now apply FileEditBytes.whole_range. Qed.
Theorem peers bs es fs : receipt=Some bs -> RootCatalog.load hash disk size ctx (RootCatalog.roots old)=Some es -> RootCatalog.load hash disk size ctx roots=Some fs -> forall peer,peer<>id -> Catalog.lookup peer es=Catalog.lookup peer fs.
Proof. unfold receipt,check;destruct owned;try discriminate;destruct (VolumePeers.peers _ _ _ _ _ _ _) eqn:P;try discriminate;intros _;eapply VolumePeers.peer_roots;exact P. Qed.
End Request.
