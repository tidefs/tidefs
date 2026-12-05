(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool Lia.
Require VolumePeers FileEditAllocation FileEditAdmission FileEditBytes FileRevision NamespacePath CrashFileView RootCatalog Frame.
Import ListNotations.
Definition other n r := negb (NamespacePath.ino r =? n)%N.
Definition find_inode q := find (fun r=>(NamespacePath.ino r=?q)%N).
Lemma find_other n q rows : q<>n -> find_inode q (filter (other n) rows)=find_inode q rows.
Proof. intro Ne;induction rows as [|r rs IH];[reflexivity|]. cbn [filter];unfold other;destruct (N.eqb_spec (NamespacePath.ino r) n);cbn [negb find_inode find];destruct (N.eqb_spec (NamespacePath.ino r) q);congruence || exact IH. Qed.
Definition row_eq (a b:Row.row) : {a=b}+{a<>b}.
Proof. decide equality;try apply N.eq_dec;apply list_eq_dec,N.eq_dec. Defined.
Record part := Part { directory:Row.row; inodes:list (list N) }.
Definition compare n a b := if row_eq (directory a) (directory b) then if list_eq_dec (list_eq_dec N.eq_dec) (filter (other n) (inodes a)) (filter (other n) (inodes b)) then true else false else false.
Lemma compare_exact n a b : compare n a b=true <-> directory a=directory b /\ filter (other n) (inodes a)=filter (other n) (inodes b).
Proof. unfold compare;destruct (row_eq _ _);[destruct (list_eq_dec _ _ _)|];intuition congruence. Qed.
(* A new inode table supplies a later parent bound, not a new identity for
   one of its unchanged rows. Both file and reader use the child's revision. *)
Lemma unchanged_ref id row p q k r : (p<=q)%N -> CrashFileView.root_ref (NamespacePath.edge id p row)=Some(k,r) -> CrashFileView.root_ref (NamespacePath.edge id q row)=Some(k,r).
Proof. intro L;unfold NamespacePath.edge,CrashFileView.root_ref;cbn [CrashFileView.ref_bytes CrashFileView.table CrashFileView.inode];destruct (CrashFileView.root_kind _) as [t|];try discriminate;destruct (Catalog.ref_decode p _ _ _) as [a|] eqn:A;try discriminate;destruct (FileRevision.check _ _ _) eqn:C;try discriminate;intros [= <- <-];erewrite VolumePeers.later_ref by eassumption;apply FileRevision.window_exact in C;assert (F:FileRevision.check (N.to_nat (NamespacePath.ino row)) (N.to_nat (Row.revision a)) (N.to_nat q)=FileRevision.Admit) by (apply FileRevision.window_exact;lia);now rewrite F. Qed.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N) (id:list N) (n:N).
Local Abbreviation m := (RootCatalog.who ctx).
Local Abbreviation load := (RootCatalog.load hash disk size ctx).
Local Abbreviation tables := (NamespacePath.tables hash disk m size).
Local Abbreviation rows := (NamespacePath.leaf_rows hash disk m size).
Definition part_at roots := match load roots with Some es=>match Catalog.lookup id es with Some env=>match NamespacePath.fs_link (RootReferences.revision (RootCatalog.get roots RootCatalog.Cat)) env with Some root=>match tables id root with Some(dir,tab)=>option_map (Part dir) (rows id NamespacePath.Inodes tab)|_=>None end|_=>None end|_=>None end|_=>None end.
Definition check old new := VolumePeers.peers hash disk size ctx id old new && match part_at old,part_at new with Some a,Some b=>compare n a b|_,_=>false end.
Theorem checked_namespace old new : check old new=true -> exists a b,part_at old=Some a /\ part_at new=Some b /\ directory a=directory b /\ (forall name,option_map (find (fun row=>Frame.equal (NamespacePath.raw_name row) name)) (rows id NamespacePath.Directory (directory a))=option_map (find (fun row=>Frame.equal (NamespacePath.raw_name row) name)) (rows id NamespacePath.Directory (directory b))) /\ forall q,q<>n -> find_inode q (inodes a)=find_inode q (inodes b).
Proof. unfold check;rewrite andb_true_iff;intros [_ H];destruct (part_at old) as [a|],(part_at new) as [b|];try discriminate;apply compare_exact in H as [D I];exists a,b;repeat split;auto;[now rewrite D|intros q N;rewrite <-(find_other n q (inodes a) N),I;now apply find_other]. Qed.
Theorem other_datasets old new es fs : check old new=true -> load old=Some es -> load new=Some fs -> forall peer,peer<>id -> Catalog.lookup peer es=Catalog.lookup peer fs.
Proof. unfold check;rewrite andb_true_iff;intros [P _];eapply VolumePeers.peer_roots;exact P. Qed.
Theorem unchanged_read row p q k r : (p<=q)%N -> CrashFileView.root_ref (NamespacePath.edge id p row)=Some(k,r) -> forall off len,CrashFileView.observe hash m size disk (NamespacePath.edge id p row) off len=CrashFileView.observe hash m size disk (NamespacePath.edge id q row) off len.
Proof. intros L P;pose proof (unchanged_ref _ _ _ _ _ _ L P) as Q;intros;unfold CrashFileView.observe,CrashFileView.open_view,CrashFileView.descriptor;rewrite P,Q;reflexivity. Qed.
Definition guard {A} old new (publish:unit->option A) := if check old new then publish tt else None.
Theorem no_labels {A} old new (publish:unit->option A) : (forall a b,part_at old=Some a -> part_at new=Some b -> directory a<>directory b \/ exists q,q<>n /\ find_inode q (inodes a)<>find_inode q (inodes b)) -> guard old new publish=None.
Proof. intro Bad;unfold guard;destruct (check old new) eqn:C;auto;apply checked_namespace in C as (a&b&A0&B&D&_&I);destruct (Bad a b A0 B) as [H|(q&N&H)];congruence || (exfalso;apply H,I,N). Qed.
Variables (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}) (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y}) (eqv:forall x y:CrashFileView.view,{x=y}+{x<>y}) (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N) (place:FilesystemTrace.placement) (fresh:CrashFileView.view).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation edit := (FileEditAllocation.receipt hash disk ctx size id n eqp eqk eqc eqv links even p b x y old roots stamp cursor place fresh).
Definition receipt len at_ op := edit len at_ op && check (RootCatalog.roots old) roots.
Theorem acknowledged len at_ op : VolumeCut.version old<VolumeCut.version tip -> receipt len at_ op=true -> (exists a b,part_at (RootCatalog.roots old)=Some a /\ part_at roots=Some b /\ directory a=directory b /\ forall q,q<>n -> find_inode q (inodes a)=find_inode q (inodes b)) /\ exists prior src dst, FileEditAdmission.select hash disk size ctx old id n=Some src /\ FileEditAdmission.select hash disk size ctx tip id n=Some dst /\ FileEditBytes.whole hash disk ctx size src=Some prior /\ forall off count,CrashFileView.observe hash m size disk dst off count=Some(SparseRead.slice off count (FileEditBytes.want prior len at_ op)).
Proof. intros G R;apply andb_true_iff in R as [E C];apply checked_namespace in C as (a&b0&A&B&D&_&I);apply (FileEditAllocation.acknowledged _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in E as (s&t&f&v&w&S&T&_&_&W&_&All);split;[exists a,b0;auto|exists f,s,t;auto]. Qed.
End Medium.
