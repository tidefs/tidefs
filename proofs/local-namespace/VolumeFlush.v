(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool Arith.PeanoNat.
Require BarrierView FlushReceipt TakeoverReceipt TakeoverGraph VolumeCut Frame RootCatalog RootHeader Frontier Catalog FilesystemTrace PoolTrace SelectedFile.
Import ListNotations.
Definition attached id cap es := match Catalog.lookup id es with Some e=>(Catalog.tag e=?Catalog.volume_tag)%N && (Catalog.capacity e=?cap)%N|None=>false end.
Lemma attached_exact id cap es : attached id cap es=true <-> exists e,Catalog.lookup id es=Some e /\ Catalog.tag e=Catalog.volume_tag /\ Catalog.capacity e=cap.
Proof. unfold attached;destruct (Catalog.lookup _ _) as [e|];[rewrite Bool.andb_true_iff,!N.eqb_eq;split;[intros [A B];exists e;auto|intros (?&[= <-]&A&B);auto]|intuition;try discriminate;destruct H as (?&?&_);discriminate]. Qed.
Section Medium.
Variables (seal:RootHeader.octets->RootHeader.octets) (hash:Frame.hash_fn) (ctx:RootHeader.context) (size:N)
 (rows:N->list (list N)->list (list N)->bool) (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y})
 (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y})
 (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (old:RootCatalog.record) (roots:RootReferences.roots) (digest:RootHeader.octets) (cursor:N) (id:list N) (cap:N).
Local Abbreviation tip := (TakeoverReceipt.successor old roots digest).
Local Abbreviation held := (BarrierView.held seal hash ctx size rows eqp eqk eqc links old roots digest cursor).
Definition fresh d v := held d=Some v /\ attached id cap (SelectedFile.entries v)=true.
Definition reply := BarrierView.run seal hash ctx size rows eqp eqk eqc links old roots digest cursor (fun _=>attached id cap).
Theorem reply_exact live after root : reply live after=(inr root,true) <-> live=true /\ root=BarrierView.stamp tip /\
 exists d v, after=Some d /\ fresh d v.
Proof. apply BarrierView.exact. Qed.
Theorem graph_receipt live after root : RootHeader.sized ctx -> VolumeCut.version old<VolumeCut.version tip ->
 reply live after=(inr root,true) -> exists d es e, after=Some d /\ root=BarrierView.stamp tip /\
 RootImage.witnesses seal ctx size d (N.even (RootHeader.generation (RootCatalog.head old))) old tip /\
 RootCatalog.load hash d size ctx roots=Some es /\ Frontier.read_root hash d ctx size roots=Some cursor /\
 Catalog.lookup id es=Some e /\ Catalog.tag e=Catalog.volume_tag /\ Catalog.capacity e=cap /\
 forall row,In row es -> exists ps,PoolTrace.entry hash d ctx size rows (SelectedFile.revision tip) row=Some ps.
Proof. intros C G H;apply reply_exact in H as (_&->&d&v&D&V&A);apply attached_exact in A as (e&I&T&Cap).
 pose proof (BarrierView.image_witnesses _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ C V) as W.
 destruct (BarrierView.graph _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G V) as (L&F&All).
 exists d,(SelectedFile.entries v),e;auto 12. Qed.
Theorem failed_sync_no_stale : reply true None=(inl BarrierView.Sync,false).
Proof. reflexivity. Qed.
(* Only the generation crosses the block audit boundary. *)
Definition audit live after := let '(outcome,usable):=reply live after in
 if usable then match FlushReceipt.receipt fst outcome with inr g=>g|inl _=>None end else None.
Theorem audit_exact live after g : audit live after=Some g <-> g=RootHeader.generation (RootCatalog.head tip) /\
 exists d v,live=true /\ after=Some d /\ fresh d v.
Proof. unfold audit;set (r:=reply live after);split.
 - destruct r as [[e|s] []] eqn:R;try discriminate;intros [= <-]. unfold r in R;apply reply_exact in R as (W&->&d&v&D&V).
   split;[reflexivity|exists d,v;auto].
 - intros (->&d&v&W&D&V);assert (r=(inr (BarrierView.stamp tip),true)) as R
   by (unfold r;apply reply_exact;split;[exact W|split;[reflexivity|exists d,v;auto]]).
   now rewrite R. Qed.
End Medium.
