(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Arith.PeanoNat Bool.Bool Lia.
Require UnchangedEdit EditExtent FileEditBytes FileEditReceipt LiveFileMap.
Import ListNotations.
(* Request coordinates are the original byte offsets, not frame numbers. *)
Inductive request := Extent (r:EditExtent.request) | Punch (offset length:nat).
Definition runs v := map LiveFileMap.run (CrashFileView.chunks v).
Definition keep limit v op := let len:=CrashFileView.eof v in match op with
 |Extent r=>UnchangedEdit.unchanged limit (N.of_nat len) r
 |Punch off count=>negb (UnchangedEdit.hit off (Nat.min (off+count) len) (runs v)) end.
Definition unchanged v op := let len:=CrashFileView.eof v in match op with
 |Extent (EditExtent.Resize n)=>n=N.of_nat len |Extent (EditExtent.Write _ count)=>count=0%N
 |Punch off count=>forall q,off<=q<Nat.min (off+count) len -> ~SparseSeek.covers true 0 (runs v) q end.
Theorem keep_exact limit v op : (N.of_nat (CrashFileView.eof v)<=limit)%N -> (keep limit v op=true <-> unchanged v op).
Proof. intro L;destruct op as [[n|o k]|off len];cbn [keep unchanged].
 - apply UnchangedEdit.keep_resize,L.
 - destruct k;[rewrite UnchangedEdit.keep_empty;tauto|unfold UnchangedEdit.unchanged,EditExtent.plan,EditExtent.write;cbn [N.eqb];destruct (limit <? o)%N,(limit-o <? N.pos p)%N;intuition discriminate].
 - rewrite negb_true_iff;destruct (UnchangedEdit.hit _ _ _) eqn:H;split;try discriminate.
   + intro X;apply UnchangedEdit.hit_exact in H as (q&R&C);exfalso;exact (X _ R C).
   + intros _ q R C;assert (UnchangedEdit.hit off (Nat.min (off+len) (CrashFileView.eof v)) (runs v)=true) by (apply UnchangedEdit.hit_exact;eauto);congruence.
   + reflexivity.
Qed.
Lemma clipped_saturation max len off count : len<=max -> Nat.min (Nat.min (off+count) max) len=Nat.min (off+count) len.
Proof. lia. Qed.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N)
 (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}) (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y}) (eqv:forall x y:CrashFileView.view,{x=y}+{x<>y})
 (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N) (id:list N) (n:N) (place:FilesystemTrace.placement) (cached:CrashFileView.view).
(* Already held when the request begins. No successor of tip is needed. *)
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation valid := (PoolTrace.validate hash disk ctx size LinkedRows.gate eqp eqk eqc).
Local Abbreviation confirm := (FileEditReceipt.confirm hash disk ctx size eqp eqk eqc eqv links even p b x y old roots stamp cursor id n place cached).
Local Abbreviation select := (FileEditAdmission.select hash disk size ctx tip id n).
Local Abbreviation whole := (FileEditBytes.whole hash disk ctx size).
Definition reply limit op := if keep limit cached op && confirm then match select with Some e=>whole e|_=>None end else None.
Theorem acknowledged limit op bs : (N.of_nat (CrashFileView.eof cached)<=limit)%N -> VolumeCut.version old<VolumeCut.version tip -> reply limit op=Some bs ->
 TakeoverReceipt.mirror p b=Some old /\ TakeoverReceipt.mirror x y=Some tip /\ Frontier.read_root hash disk ctx size roots=Some cursor /\
 (exists u,SelectedFile.recover hash disk ctx size valid [old;tip]=Some u /\ SelectedFile.source u=tip) /\ exists e v,select=Some e /\ CrashFileView.open_view hash (RootCatalog.who ctx) size disk e=Some v /\ v=cached /\ unchanged v op /\ (exists k r,CrashFileView.root_ref e=Some(k,r) /\ FilesystemTrace.root e k r=place) /\ forall off count,CrashFileView.observe hash (RootCatalog.who ctx) size disk e off count=Some(SparseRead.slice off count bs).
Proof. intros L G;unfold reply;destruct (_ && _) eqn:C;try discriminate;apply andb_true_iff in C as (K&C);apply keep_exact in K;auto.
 pose proof C as R;apply (FileEditReceipt.recoverable_edit _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in R as (P&Q&F&Rec&_);apply FileEditReceipt.matching_edit in C as (_&e&S&Root&V);rewrite S;intro W;repeat split;auto;exists e,cached;repeat split;auto;now apply FileEditBytes.whole_range. Qed.
Theorem linked_identity e : select=Some e -> CrashFileView.dataset e=id /\ CrashFileView.inode e=n /\ exists dir tab names rows name,
 FileEditAdmission.inode hash disk size ctx id n dir tab=Some e /\
 NamespacePath.leaf_rows hash disk (RootCatalog.who ctx) size id NamespacePath.Directory dir=Some names /\ In name names /\ NamespacePath.birth name=n /\ NamespacePath.leaf_rows hash disk (RootCatalog.who ctx) size id NamespacePath.Inodes tab=Some rows.
Proof. intro S;apply FileEditAdmission.selected_inode in S as (es&env&manifest&dir&tab&_&_&_&_&I);pose proof I as D;apply FileEditAdmission.named_inode in D as (ds&xs&nm&row&L&T&InD&K&_&N&_&->);cbn;split;auto;split;auto;eauto 10. Qed.
Lemma byte_count e bs : CrashFileView.open_view hash (RootCatalog.who ctx) size disk e=Some cached -> whole e=Some bs -> length bs=CrashFileView.eof cached.
Proof. intros V;unfold FileEditBytes.whole;rewrite V;destruct (CrashFileView.observe _ _ _ _ _ _ _) as [xs|];try discriminate;destruct (Nat.eqb _ _) eqn:E;try discriminate;intros [= <-];now apply Nat.eqb_eq. Qed.
Theorem resize_bytes limit want bs : (N.of_nat (CrashFileView.eof cached)<=limit)%N -> VolumeCut.version old<VolumeCut.version tip -> reply limit (Extent (EditExtent.Resize want))=Some bs -> N.of_nat(length bs)=want.
Proof. intros L G H;pose proof (acknowledged _ _ _ L G H) as (_&_&_&_&e&v&S&V&->&K&_);cbn [unchanged] in K;unfold reply in H;destruct (_ && _) eqn:C;try discriminate;rewrite S in H;rewrite (byte_count _ _ V H);congruence. Qed.
Theorem unreadable_no_reply limit op : (forall e,select=Some e -> whole e=None) -> reply limit op=None.
Proof. intro Bad;unfold reply;destruct (_ && _);auto;destruct select eqn:S;auto. Qed.
End Medium.
