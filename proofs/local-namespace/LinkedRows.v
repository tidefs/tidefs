(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Bool.Bool Sorting.Sorted Lia.
Require Names Inodes Frame Row FilesystemTrace NamespacePath PoolTrace CrashFileView SelectedFile RootCatalog Catalog.
Import ListNotations.

Definition linked ns := Inodes.BirthSet.elements (Inodes.linked ns).
Fixpoint pairs (ids births:list N) := match ids,births with [],[]=>true | n::rest,b::bs=>(n=?b)%N && pairs rest bs | _,_=>false end.
Lemma pairs_exact ids births : pairs ids births=true <-> ids=births.
Proof. revert births;induction ids as [|n ids IH];intros [|b bs];cbn [pairs];try (split;congruence).
 rewrite andb_true_iff,N.eqb_eq,IH;split;[intros [-> ->]|intros [= -> ->]];auto. Qed.
Definition gate parent dr ir := match Names.read_rows None parent dr with None=>false | Some ns=>pairs (linked ns) (map NamespacePath.ino ir) end.
Theorem gate_exact parent dr ir : gate parent dr ir=true <-> exists ns,Names.read_rows None parent dr=Some ns /\ Inodes.enumeration ns (map NamespacePath.ino ir).
Proof. unfold gate;destruct (Names.read_rows _ _ _) as [ns|] eqn:N.
 - rewrite pairs_exact;split;[intros <-;exists ns;split;[reflexivity|apply Inodes.enumerated]|].
   intros (?&[= <-]&E);destruct (Inodes.enumerated ns) as [S Members];destruct E as [T I];apply Inodes.same_sorted;auto;intro n;rewrite Members,I;reflexivity.
 - split;[discriminate|intros (?&F&_);discriminate]. Qed.
Lemma decoded_fields prev parent r e : Names.decode prev parent r=Some e -> Names.name e=NamespacePath.raw_name r /\ Names.inode e=NamespacePath.birth r.
Proof. unfold Names.decode,Names.offsets;destruct (_ && Names.an_inode _ _) eqn:G;try discriminate;intros [= <-].
 apply andb_true_iff in G as [G _];repeat rewrite andb_true_iff in G.
 change (firstn (N.to_nat (Row.get (firstn Names.width_len r))) (firstn Names.room (skipn Names.reserved (skipn Names.width_len r)))=NamespacePath.raw_name r /\ Row.get (skipn Names.room (skipn Names.reserved (skipn Names.width_len r)))=NamespacePath.birth r).
 unfold NamespacePath.raw_name,NamespacePath.birth;rewrite firstn_firstn,!skipn_skipn.
 assert (L:(N.to_nat (Row.get (firstn Names.width_len r))<=Names.maximum)%nat) by (apply Nat.leb_le;tauto).
 rewrite Nat.min_l;[split;reflexivity|unfold Names.maximum,Names.room in *;lia]. Qed.
Lemma ids_and_names prev parent dr ns : Names.read_rows prev parent dr=Some ns ->
 map NamespacePath.raw_name dr=map Names.name ns /\ map NamespacePath.birth dr=map Names.inode ns.
Proof. revert prev ns;induction dr as [|r dr IH];intros prev ns;cbn [Names.read_rows];[now intros [= <-]|].
 destruct (Names.decode _ _ _) as [e|] eqn:R;try discriminate;destruct (Names.read_rows _ _ _) as [es|] eqn:Rows;try discriminate.
 intros [= <-];destruct (IH _ _ Rows) as [A B];destruct (decoded_fields _ _ _ _ R) as [C D];cbn [map];now rewrite A,B,C,D. Qed.
Lemma sorted_unique xs : StronglySorted N.lt xs -> NoDup xs.
Proof. induction 1;constructor;auto;intro I;rewrite Forall_forall in H0;specialize (H0 _ I);lia. Qed.
Lemma unique_key {A K} (f:A->K) xs x y : NoDup (map f xs) -> In x xs -> In y xs -> f x=f y -> x=y.
Proof. induction xs as [|h xs IH];[contradiction|]. cbn [map];intros D;inversion D as [|? ? Not U];subst. intros [<-|X] [<-|Y] E;auto.
 - exfalso;apply Not;rewrite E;now apply in_map.
 - exfalso;apply Not;rewrite <-E;now apply in_map. Qed.
Theorem linked_exact parent dr ir : gate parent dr ir=true ->
 NoDup (map NamespacePath.ino ir) /\ (forall d,In d dr -> exists! i, In i ir /\ NamespacePath.ino i=NamespacePath.birth d) /\
 (forall i,In i ir -> exists d,In d dr /\ NamespacePath.birth d=NamespacePath.ino i).
Proof. intros G;apply gate_exact in G as (ns&Rows&S&I);destruct (ids_and_names _ _ _ _ Rows) as [_ B];rewrite <-B in I.
 apply sorted_unique in S;split;auto;split.
 - intros d D;assert (J:In (NamespacePath.birth d) (map NamespacePath.ino ir)) by (apply I;now apply in_map).
   apply in_map_iff in J as (i&Eq&J);exists i;split;auto;intros y [Y E];eapply unique_key; eauto;congruence.
 - intros i J;assert (D:In (NamespacePath.ino i) (map NamespacePath.birth dr)) by (apply I;now apply in_map).
   apply in_map_iff in D as (d&E&D);exists d;auto. Qed.
Lemma find_key {A K} (f:A->K) (eqb:K->K->bool) (correct:forall a b,eqb a b=true <-> a=b) xs x :
 NoDup (map f xs) -> In x xs -> find (fun z=>eqb (f z) (f x)) xs=Some x.
Proof. intros D I;destruct (find _ _) as [y|] eqn:F.
 - apply find_some in F as [Y E];apply correct in E;f_equal;eapply unique_key;eauto.
 - apply find_none with (x:=x) in F;auto;rewrite (proj2 (correct _ _) eq_refl) in F;discriminate. Qed.
Theorem lookup_total parent owner rev dr ir d : Forall Row.octets dr -> gate parent dr ir=true -> In d dr ->
 exists i, In i ir /\ NamespacePath.ino i=NamespacePath.birth d /\
 NamespacePath.lookup owner rev (NamespacePath.raw_name d) dr ir=Some (NamespacePath.edge owner rev i).
Proof. intros Bytes G D;destruct (linked_exact _ _ _ G) as [U [Each _]]. destruct (Each _ D) as [i [[I E] _]].
 apply gate_exact in G as (ns&N&_);destruct (ids_and_names _ _ _ _ N) as [Names _].
 assert (ND:NoDup (map NamespacePath.raw_name dr)) by (rewrite Names;eapply Names.no_duplicate_names;eauto).
 exists i;repeat split;auto. unfold NamespacePath.lookup;rewrite (find_key _ _ Frame.equal_true _ _ ND D),<-E.
 now rewrite (find_key _ _ N.eqb_eq _ _ U I). Qed.

(* Real recovery consumes one expected id per row and runs file_data before
   advancing. This covers both direct and indirect roots, unlike a data-only
   table decoder. An error never returns a partially constructed inode map. *)
Fixpoint checked_files owner rev ids ir : FilesystemTrace.job unit := match ids,ir with
 | [],[]=>FilesystemTrace.Done unit tt | n::rest,i::more=>if (n=?NamespacePath.ino i)%N then
 FilesystemTrace.bind (FilesystemTrace.file (NamespacePath.edge owner rev i)) (fun _=>checked_files owner rev rest more) else FilesystemTrace.Stop unit
 | _,_=>FilesystemTrace.Stop unit end.
Theorem interleaved_rows hash disk m size owner rev ids ir : FilesystemTrace.dry hash disk m size (checked_files owner rev ids ir)=
 if pairs ids (map NamespacePath.ino ir) then FilesystemTrace.dry hash disk m size (FilesystemTrace.files owner rev ir) else None.
Proof. revert ir;induction ids as [|n ids IH];intros [|i ir];cbn [checked_files pairs map];try reflexivity.
 destruct (n=?NamespacePath.ino i)%N;cbn [andb];[|reflexivity]. cbn [FilesystemTrace.files];rewrite !FilesystemTrace.dry_bind.
 destruct (FilesystemTrace.dry _ _ _ _ _) as [[v ps]|];[rewrite IH|];destruct (pairs ids (map NamespacePath.ino ir));reflexivity. Qed.

Theorem admitted_filesystem hash disk m size id manifest ps : FilesystemTrace.dry hash disk m size (FilesystemTrace.tree gate id manifest)=Some (tt,ps) ->
 exists dir tab dr ir, NamespacePath.tables hash disk m size id manifest=Some (dir,tab) /\
 NamespacePath.leaf_rows hash disk m size id NamespacePath.Directory dir=Some dr /\ NamespacePath.leaf_rows hash disk m size id NamespacePath.Inodes tab=Some ir /\
 (forall d,In d dr -> exists! i,In i ir /\ NamespacePath.ino i=NamespacePath.birth d) /\
 (forall i,In i ir -> exists d,In d dr /\ NamespacePath.birth d=NamespacePath.ino i) /\
 (forall d,Forall Row.octets dr -> In d dr -> exists i,In i ir /\ NamespacePath.resolve hash disk m size id manifest (NamespacePath.raw_name d)=Some (NamespacePath.edge id (Row.revision tab) i)).
Proof. intro H;apply FilesystemTrace.filesystem_coverage in H as (dir&tab&dr&ir&T&D&I&G&_);destruct (linked_exact _ _ _ G) as [_ [Each Linked]].
 exists dir,tab,dr,ir;repeat split;auto;intros d Bytes J;destruct (lookup_total _ id (Row.revision tab) _ _ _ Bytes G J) as (i&At&_&L).
 exists i;split;auto;unfold NamespacePath.resolve;now rewrite T,D,I. Qed.

Definition write_inode (x:N*list N) := Row.put 8 (fst x) ++ snd x.
Lemma written_id n wire : (n<Row.bound 8)%N -> NamespacePath.ino (write_inode (n,wire))=n.
Proof. intro Fit;unfold NamespacePath.ino,write_inode;cbn [fst snd]. erewrite <-Row.put_length at 1;rewrite Names.take_head;now apply Row.get_put. Qed.
Theorem writer_gate parent ns rows : Names.writable parent None ns -> Forall (fun x=>(fst x<Row.bound 8)%N) rows ->
 gate parent (map Names.encode ns) (map write_inode rows)=pairs (linked ns) (map fst rows).
Proof. intros W F;unfold gate;rewrite Names.write_read by exact W;f_equal;rewrite map_map;apply map_ext_Forall.
 eapply Forall_impl;[|exact F];intros [n w] H;now apply written_id. Qed.

Theorem selected_namespace hash disk c size eqp eqk eqc pre tip v e r :
 SelectedFile.recover hash disk c size (PoolTrace.validate hash disk c size gate eqp eqk eqc) (pre++[tip])=Some v ->
 In e (SelectedFile.entries v) -> Catalog.tag e=1%N -> NamespacePath.fs_link (SelectedFile.revision tip) e=Some r ->
 exists dir tab dr ir, NamespacePath.tables hash disk (RootCatalog.who c) size (Catalog.dataset e) r=Some (dir,tab) /\
 NamespacePath.leaf_rows hash disk (RootCatalog.who c) size (Catalog.dataset e) NamespacePath.Directory dir=Some dr /\
 NamespacePath.leaf_rows hash disk (RootCatalog.who c) size (Catalog.dataset e) NamespacePath.Inodes tab=Some ir /\
 (forall d,In d dr -> exists! i,In i ir /\ NamespacePath.ino i=NamespacePath.birth d) /\
 (forall i,In i ir -> exists d,In d dr /\ NamespacePath.birth d=NamespacePath.ino i).
Proof. intros R I Tag Link;apply PoolTrace.selected_every_dataset in R as (limit&visits&_&E&_).
 apply PoolTrace.collect_exact in E;destruct (PoolTrace.every_occurrence _ _ _ _ E I) as (ps&_&Read).
 unfold PoolTrace.entry in Read;rewrite Tag in Read;change (PoolTrace.classify 1%N) with (Some PoolTrace.Filesystem) in Read;
 cbn [PoolTrace.link] in Read;rewrite Link in Read.
 destruct (FilesystemTrace.dry _ _ _ _ _) as [[[] out]|] eqn:Walk;try discriminate.
 apply admitted_filesystem in Walk as (dir&tab&dr&ir&T&D&J&Each&All&_);exists dir,tab,dr,ir;repeat split;auto. Qed.
