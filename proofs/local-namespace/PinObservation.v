(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require AttachmentPin AttachmentObserve FileBirth LiveFileMap VolumeCut TakeoverReceipt.
Import ListNotations.
Inductive origin := Linked | Detached.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N) (id:list N) (n:N)
 (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}) (place:FilesystemTrace.placement)
 (same:forall x y:list FileMapWire.desc,{x=y}+{x<>y}) (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool)
 (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation scan := (TakeoverReceipt.gather links (VolumeCut.version tip) even p b x y).
Local Abbreviation current := (FileBirth.part_at hash disk ctx size id tip).
Local Abbreviation row f := (FileEditScope.find_inode n (FileBirth.ir f)).
Local Abbreviation edge f r := (NamespacePath.edge id (Row.revision (FileBirth.tab f)) r).
Definition classify f := match row f with None=>Some Detached|Some r=>let e:=edge f r in
 match CrashFileView.root_ref e with Some(k,v)=>if eqp (FilesystemTrace.root e k v) place then Some Linked else None|_=>None end end.
Definition binding := match scan with GenesisScan.Retained _=>if TakeoverReceipt.pair_ok p b old && TakeoverReceipt.pair_ok x y tip then match current with Some f=>classify f|_=>None end else None|_=>None end.
Theorem checked o : VolumeCut.version old<VolumeCut.version tip -> binding=Some o ->
 scan=GenesisScan.Retained [old;tip] /\ TakeoverReceipt.mirror p b=Some old /\ TakeoverReceipt.mirror x y=Some tip /\ exists f,current=Some f /\ match o with Detached=>row f=None|Linked=>exists r k v,row f=Some r /\ CrashFileView.root_ref (edge f r)=Some(k,v) /\ FilesystemTrace.root (edge f r) k v=place end.
Proof. intros G;unfold binding;destruct scan as [err|rs] eqn:S;try discriminate;destruct (_ && _) eqn:J;try discriminate;apply andb_true_iff in J as (P&Q);pose proof (TakeoverReceipt.gathered _ _ _ _ _ _ _ _ _ _ G P Q S) as A;apply TakeoverReceipt.pair_ok_exact in P,Q;destruct current as [f|] eqn:F;try discriminate;unfold classify;destruct (row f) as [r|] eqn:R.
 - destruct (CrashFileView.root_ref _) as [[k v]|] eqn:E;try discriminate;destruct (eqp _ _) as [Eq|];try discriminate;intros [= <-];subst rs;split;[reflexivity|];split;[exact P|];split;[exact Q|];exists f;split;[reflexivity|];exists r,k,v;auto.
 - intros [= <-];subst rs;split;[reflexivity|];split;[exact P|];split;[exact Q|];exists f;auto. Qed.
Lemma linked_names f : current=Some f -> LinkedRows.gate (Row.revision (FileBirth.dr f)) (FileBirth.ds f) (FileBirth.ir f)=true.
Proof. unfold FileBirth.part_at;destruct (RootCatalog.load _ _ _ _ _) as [es|];try discriminate;destruct (Catalog.lookup id es) as [env|];try discriminate;destruct (NamespacePath.fs_link _ env) as [root|];try discriminate;destruct (NamespacePath.tables _ _ _ _ _ _) as [[d t]|];try discriminate;destruct (NamespacePath.leaf_rows hash disk (RootCatalog.who ctx) size id NamespacePath.Directory d) as [ds|] eqn:D;try discriminate;destruct (NamespacePath.leaf_rows hash disk (RootCatalog.who ctx) size id NamespacePath.Inodes t) as [ir|];try discriminate;destruct (LinkedRows.gate (Row.revision d) ds ir) eqn:G;try discriminate;intros [= <-];exact G. Qed.
Theorem detached_has_no_name f : current=Some f -> row f=None -> forall d,In d (FileBirth.ds f) -> NamespacePath.birth d<>n.
Proof. intros F R d I B;apply linked_names,LinkedRows.linked_exact in F as (_&All&_);destruct (All d I) as (r&(InR&Eq)&_);pose proof (find_none _ _ R r InR) as Z;change ((NamespacePath.ino r=?n)%N=false) in Z;rewrite Eq,B,N.eqb_refl in Z;discriminate. Qed.
(* A missing leaf or rejected catalog is never the successful absence above. *)
Theorem unreadable_not_detached : current=None -> binding=None.
Proof. intro F;unfold binding;destruct scan;auto;destruct (_ && _);auto;rewrite F;reflexivity. Qed.
Variable eqr:forall r s:Row.row,{r=s}+{r<>s}.
Variable cached:AttachmentPin.pin.
Local Abbreviation e := (CrashFileView.E id n (RootHeader.generation (RootCatalog.head tip)) (AttachmentPin.root_bytes cached)).
Local Abbreviation m := (RootCatalog.who ctx).
Local Abbreviation file := (AttachmentPin.cached cached).
Inductive request := Read (off count:nat) | Seek (off:nat) (data:bool).
Inductive answer := Bytes (out:list N) | Offset (at_:option nat).
(* The pin root, including its physical address, is the one checked above.
   Direct seek doesn't read file payload. Indirect seek verifies map, not
   children. Both direct and indirect reads fetch only overlapping data. *)
Definition query op := match CrashFileView.root_ref e,file with
 |Some(Frame.Data,r),CrashFileView.Direct s=>if eqp (FilesystemTrace.root e Frame.Data r) place then if eqr r s then
 match op with Read off count=>option_map Bytes (RecoveredRead.clipped hash disk m size id n [EditRows.Data r] (N.to_nat(Row.payload_len r)) off count)
 |Seek off want=>Some(Offset(SparseSeek.seek want off [LiveFileMap.run (EditRows.Data r)])) end else None else None
 |Some(Frame.Metadata,r),CrashFileView.Indirect cs=>if eqp (FilesystemTrace.root e Frame.Metadata r) place then match op with
 |Read off count=>option_map Bytes (LiveFileMap.read hash disk m size e same r cs off count)
 |Seek off want=>option_map Offset (LiveFileMap.seek hash disk m size e same r cs off want) end else None|_,_=>None end.
Definition reply op := match binding with Some _=>query op|_=>None end.
Lemma admitted op a : reply op=Some a -> exists o,binding=Some o /\ query op=Some a.
Proof. unfold reply;destruct binding;intuition eauto;discriminate. Qed.
Local Abbreviation bytes := (RecoveredRead.logical_bytes hash disk m size id n).
Theorem read_exact off count out : reply (Read off count)=Some(Bytes out) ->
 let cs:=CrashFileView.chunks file in SparseRead.collect (SparseRead.slice off (RecoveredRead.window (CrashFileView.eof file) off count) (flat_map bytes cs))=Some out.
Proof. intro R;apply admitted in R as (_&_&Q);unfold query in Q;destruct (CrashFileView.root_ref e) as [[k r]|] eqn:E;try discriminate;destruct k,file as [s|cs];try discriminate;destruct (eqp _ _);try discriminate.
 - destruct (eqr r s);try discriminate;subst s;destruct (RecoveredRead.clipped _ _ _ _ _ _ _ _ _ _) as [out'|] eqn:C;try discriminate;injection Q as <-;unfold RecoveredRead.clipped in C;rewrite RecoveredRead.range_exact in C;exact C.
 - destruct (LiveFileMap.read _ _ _ _ _ _ _ _ _ _) as [out'|] eqn:C;try discriminate;injection Q as <-;unfold LiveFileMap.read in C;destruct (LiveFileMap.agree _ _ _ _ _ _ _ _) eqn:A;try discriminate;unfold RecoveredRead.clipped in C;rewrite RecoveredRead.range_exact in C;exact C. Qed.
Theorem seek_exact off want result : reply (Seek off want)=Some(Offset result) -> SparseSeek.answer (SparseSeek.eligible want off (map LiveFileMap.run (CrashFileView.chunks file))) result.
Proof. intro R;apply admitted in R as (_&_&Q);unfold query in Q;destruct (CrashFileView.root_ref e) as [[k r]|] eqn:E;try discriminate;destruct k,file as [s|cs];try discriminate;destruct (eqp _ _);try discriminate.
 - destruct (eqr r s);try discriminate;subst s;injection Q as <-;apply SparseSeek.seek_is_first.
 - destruct (LiveFileMap.seek _ _ _ _ _ _ _ _ _ _) as [v|] eqn:S;try discriminate;injection Q as <-;eapply LiveFileMap.seek_exact in S;[tauto|exact E]. Qed.
Theorem linked_or_detached op a : VolumeCut.version old<VolumeCut.version tip -> reply op=Some a ->
 exists f,current=Some f /\ ((exists r k v,row f=Some r /\ CrashFileView.root_ref (edge f r)=Some(k,v) /\ FilesystemTrace.root (edge f r) k v=place) \/ (row f=None /\ forall d,In d (FileBirth.ds f) -> NamespacePath.birth d<>n)).
Proof. intros G R;apply admitted in R as (o&B&_);apply (checked _ G) in B as (_&_&_&f&F&A);exists f;split;auto;destruct o;[left;exact A|right;split;auto;now apply detached_has_no_name]. Qed.
End Medium.
