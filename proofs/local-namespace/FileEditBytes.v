(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool Arith.PeanoNat Lia.
Require EditBytes CrashFileView RecoveredRead SparseRead Frame RootCatalog FileEditAdmission FileEditReceipt TakeoverReceipt VolumeCut.
Import ListNotations.
Inductive change := Write (bytes:list N) | Punch (width:nat).
Definition payload op := match op with Write b=>b|Punch k=>repeat 0%N k end.
Definition span op := match op with Write b=>length b|Punch k=>k end.
Lemma payload_length op : length (payload op)=span op.
Proof. destruct op;cbn;auto using repeat_length. Qed.
(* Independent of the staging algorithm's chunk boundaries and reuse decisions. *)
Definition want prior len at_ op := EditBytes.patch at_ (payload op) (EditBytes.grow 0%N len prior).
Theorem bytes_exact prior len at_ op : at_+span op<=len -> length (want prior len at_ op)=len /\ forall j,j<len -> nth j (want prior len at_ op) 0%N=(if (at_<=?j) && (j<?at_+span op) then match op with Write b=>nth (j-at_) b 0%N|Punch _=>0%N end else nth j prior 0%N).
Proof. intro Fit;unfold want;pose proof (EditBytes.grow_length 0%N len prior) as L;split;[rewrite EditBytes.patch_length by (rewrite L,payload_length;lia);exact L|]. intros j J;rewrite EditBytes.patch_nth by (rewrite ?L,?payload_length;lia);rewrite payload_length,EditBytes.grow_nth by lia;destruct (_ && _);auto;destruct op;cbn;auto using nth_repeat. Qed.
Lemma uncollect {A} xs (bs:list A) : SparseRead.collect xs=Some bs -> xs=map (@Some A) bs.
Proof. revert bs;induction xs as [|[a|] xs IH];intros bs;cbn;try discriminate;[intros [= <-];reflexivity|destruct (SparseRead.collect xs) as [tl|];try discriminate;intros [= <-];cbn;f_equal;auto]. Qed.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N).
Local Abbreviation m := (RootCatalog.who ctx).
Local Abbreviation view := (CrashFileView.open_view hash m size disk).
Local Abbreviation read := (CrashFileView.observe hash m size disk).
Definition whole e := match view e with None=>None|Some v=>let end_:=CrashFileView.eof v in match read e 0 end_ with Some bs=>if length bs=?end_ then Some bs else None|None=>None end end.
Theorem whole_range e bs : whole e=Some bs -> forall off count,read e off count=Some(SparseRead.slice off count bs).
Proof. unfold whole;destruct (view e) as [v|] eqn:V;try discriminate. unfold CrashFileView.observe;rewrite V;unfold RecoveredRead.clipped;rewrite RecoveredRead.range_exact;unfold RecoveredRead.window,RecoveredRead.available_with;rewrite Nat.sub_0_r,Nat.min_id;unfold SparseRead.slice;cbn [skipn]. set (end_:=CrashFileView.eof v);set (xs:=flat_map _ _);destruct (SparseRead.collect (firstn end_ xs)) as [a|] eqn:C;try discriminate;destruct (length a=?end_) eqn:L;try discriminate;intros [= <-] off count;apply Nat.eqb_eq in L;apply uncollect in C;rewrite RecoveredRead.range_exact;unfold SparseRead.slice;fold xs;rewrite <-firstn_firstn,<-skipn_firstn_comm,C,skipn_map,firstn_map,SparseRead.collect_map;reflexivity. Qed.
Variables (id:list N) (n:N).
Definition image r := match FileEditAdmission.select hash disk size ctx r id n with Some e=>whole e|None=>None end.
Definition check prior tip len at_ op := match image prior,image tip with Some old,Some new=>(at_+span op<=?len) && Frame.equal new (want old len at_ op)|_,_=>false end.
Theorem checked_images prior tip len at_ op : check prior tip len at_ op=true <-> exists old, image prior=Some old /\ at_+span op<=len /\ image tip=Some(want old len at_ op).
Proof. unfold check;destruct (image prior) as [a|],(image tip) as [b|];try (split;[discriminate|intros (?&E&_&V);congruence]);rewrite andb_true_iff,Nat.leb_le,Frame.equal_true;split;[intros [F ->];exists a;auto|intros (?&[= <-]&F&[= ->]);auto]. Qed.
Theorem read_after_edit prior tip len at_ op : check prior tip len at_ op=true -> exists src dst old,
 FileEditAdmission.select hash disk size ctx prior id n=Some src /\ FileEditAdmission.select hash disk size ctx tip id n=Some dst /\ whole src=Some old /\ length (want old len at_ op)=len /\
 (forall off count,read src off count=Some(SparseRead.slice off count old) /\ read dst off count=Some(SparseRead.slice off count (want old len at_ op))) /\
 (forall j,j<len -> nth j (want old len at_ op) 0%N=(if (at_<=?j) && (j<?at_+span op) then match op with Write b=>nth (j-at_) b 0%N|Punch _=>0%N end else nth j old 0%N)).
Proof. rewrite checked_images;intros (old&S&F&T);unfold image in S,T;destruct (FileEditAdmission.select _ _ _ _ prior _ _) as [src|] eqn:P,(FileEditAdmission.select _ _ _ _ tip _ _) as [dst|] eqn:Q;try discriminate;destruct (bytes_exact old _ _ _ F) as [L B];exists src,dst,old;repeat split;auto using whole_range. Qed.
Variables (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}) (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y}) (eqv:forall x y:CrashFileView.view,{x=y}+{x<>y}) (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N) (place:FilesystemTrace.placement) (fresh:CrashFileView.view).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation graph := (FileEditReceipt.confirm hash disk ctx size eqp eqk eqc eqv links even p b x y old roots stamp cursor id n place fresh).
Definition receipt len at_ op := graph && check old tip len at_ op.
Theorem acknowledged len at_ op : VolumeCut.version old<VolumeCut.version tip -> receipt len at_ op=true -> TakeoverReceipt.mirror p b=Some old /\ TakeoverReceipt.mirror x y=Some tip /\ exists prior src dst,whole src=Some prior /\ FileEditAdmission.select hash disk size ctx old id n=Some src /\ FileEditAdmission.select hash disk size ctx tip id n=Some dst /\ forall off count,read dst off count=Some(SparseRead.slice off count (want prior len at_ op)).
Proof. intros G H;apply andb_true_iff in H as [A B];apply (FileEditReceipt.recoverable_edit _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in A as (P&Q&_);apply read_after_edit in B as (s&d&a&S&D&W&L&R&_);split;[exact P|];split;[exact Q|];exists a,s,d;repeat split;auto;intros;apply R. Qed.
Theorem different_bytes_refuse len at_ op a b' : image old=Some a -> image tip=Some b' -> b'<>want a len at_ op -> receipt len at_ op=false.
Proof. intros S T Diff;destruct (receipt _ _ _) eqn:R;auto;apply andb_true_iff in R as [_ C];apply checked_images in C as (old'&E&F&V);congruence. Qed.
End Medium.
