(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool Arith.PeanoNat.
Require BarrierView FlushReceipt TakeoverReceipt TakeoverGraph VolumeCut Frame RootCatalog RootHeader Frontier Catalog FilesystemTrace PoolTrace SelectedFile.
Import ListNotations.
Definition attached id cap es := match Catalog.lookup id es with Some e=>(Catalog.tag e=?Catalog.volume_tag)%N && (Catalog.capacity e=?cap)%N|None=>false end.
Lemma attached_exact id cap es : attached id cap es=true <-> exists e,Catalog.lookup id es=Some e /\ Catalog.tag e=Catalog.volume_tag /\ Catalog.capacity e=cap.
Proof. unfold attached;destruct (Catalog.lookup _ _) as [e|];[rewrite Bool.andb_true_iff,!N.eqb_eq;split;[intros [A B];exists e;auto|intros (?&[= <-]&A&B);auto]|intuition;try discriminate;destruct H as (?&?&_);discriminate]. Qed.
Section Medium.
Variables (hash:Frame.hash_fn) (ctx:RootHeader.context) (size:N)
 (rows:N->list (list N)->list (list N)->bool) (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y})
 (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y}).
Definition fresh disk links even p b x y old roots stamp cursor id cap := let new:=TakeoverReceipt.successor old roots stamp in
 TakeoverReceipt.owner hash disk ctx size rows eqp eqk eqc (attached id cap) links (VolumeCut.version new) even p b x y old roots stamp cursor.
Definition reply live after links even p b x y old roots stamp cursor id cap :=
 BarrierView.run hash ctx size rows eqp eqk eqc links even p b x y old roots stamp cursor (fun _=>attached id cap) live after.
Theorem reply_exact live after links even p b x y old roots stamp cursor id cap root :
 reply live after links even p b x y old roots stamp cursor id cap=(inr root,true) <->
 live=true /\ root=BarrierView.stamp (TakeoverReceipt.successor old roots stamp) /\ exists disk es,after=Some disk /\ fresh disk links even p b x y old roots stamp cursor id cap=Some es.
Proof. unfold reply,fresh,TakeoverReceipt.owner;rewrite BarrierView.exact;split.
 - intros (->&->&d&v&D&H&A);repeat split;exists d,(SelectedFile.entries v);now rewrite H,A.
 - intros (->&->&d&es&D&O);destruct (TakeoverReceipt.held_view _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _) as [v|] eqn:H in O;try discriminate.
   destruct (attached _ _ _) eqn:A in O;try discriminate;repeat split;exists d,v;auto. Qed.
Theorem graph_receipt live after links even p b x y old roots stamp cursor id cap root : let new:=TakeoverReceipt.successor old roots stamp in VolumeCut.version old<VolumeCut.version new ->
 reply live after links even p b x y old roots stamp cursor id cap=(inr root,true) -> exists disk es e,
 after=Some disk /\ root=BarrierView.stamp new /\ TakeoverReceipt.mirror p b=Some old /\ TakeoverReceipt.mirror x y=Some new /\
 RootCatalog.load hash disk size ctx roots=Some es /\ Frontier.read_root hash disk ctx size roots=Some cursor /\
 Catalog.lookup id es=Some e /\ Catalog.tag e=Catalog.volume_tag /\ Catalog.capacity e=cap /\
 forall row,In row es -> exists ps,PoolTrace.entry hash disk ctx size rows (SelectedFile.revision new) row=Some ps.
Proof. intros new G H;apply reply_exact in H as (_&->&disk&es&D&F);unfold fresh in F;pose proof F as V;apply (TakeoverReceipt.owner_exact _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in V as (P&Q&_&R);apply TakeoverGraph.reviewed_catalog in R as (v&_&_&_&_&A&_);apply attached_exact in A as (e&I&T&C);apply (TakeoverReceipt.owner_graph _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in F as (Cat&Fr&All);exists disk,es,e;repeat split;auto. Qed.
Theorem failed_sync_no_stale links even p b x y old roots stamp cursor id cap :
 reply true None links even p b x y old roots stamp cursor id cap=(inl BarrierView.Sync,false).
Proof. reflexivity. Qed.
(* Only the generation crosses the block audit boundary. A failed operation
   cannot satisfy a receipt by falling back to an earlier cached generation. *)
Definition audit live after links even p b x y old roots stamp cursor id cap :=
 let '(outcome,usable):=reply live after links even p b x y old roots stamp cursor id cap in
 if usable then match FlushReceipt.receipt fst outcome with inr g=>g|inl _=>None end else None.
Theorem audit_exact live after links even p b x y old roots stamp cursor id cap g :
 audit live after links even p b x y old roots stamp cursor id cap=Some g <->
 g=RootHeader.generation (RootCatalog.head (TakeoverReceipt.successor old roots stamp)) /\
 exists disk es,live=true /\ after=Some disk /\ fresh disk links even p b x y old roots stamp cursor id cap=Some es.
Proof. unfold audit;set (r:=reply _ _ _ _ _ _ _ _ _ _ _ _ _ _).
 split.
 - destruct r as [[e|s] []] eqn:R;try discriminate;intros [= <-]. unfold r in R;apply reply_exact in R as (W&->&d&es&D&O).
   split;auto;exists d,es;auto.
 - intros (->&d&es&W&D&O);assert (r=(inr (BarrierView.stamp (TakeoverReceipt.successor old roots stamp)),true)) as R
   by (unfold r;apply reply_exact;repeat split;auto;exists d,es;auto).
   now rewrite R. Qed.
End Medium.
