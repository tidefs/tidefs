(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool Arith.PeanoNat.
Require FlushReceipt TakeoverReceipt TakeoverGraph VolumeCut Frame RootCatalog RootHeader Frontier Catalog FilesystemTrace PoolTrace SelectedFile.
Import ListNotations.
Definition attached id cap es := match Catalog.lookup id es with Some e=>(Catalog.tag e=?Catalog.volume_tag)%N && (Catalog.capacity e=?cap)%N|None=>false end.
Lemma attached_exact id cap es : attached id cap es=true <-> exists e,Catalog.lookup id es=Some e /\ Catalog.tag e=Catalog.volume_tag /\ Catalog.capacity e=cap.
Proof. unfold attached;destruct (Catalog.lookup _ _) as [e|];[rewrite Bool.andb_true_iff,!N.eqb_eq;split;[intros [A B];exists e;auto|intros (?&[= <-]&A&B);auto]|intuition;try discriminate;destruct H as (?&?&_);discriminate]. Qed.
Inductive fault := NotOwner | Barrier | Graph.
Section Medium.
Variables (hash:Frame.hash_fn) (ctx:RootHeader.context) (size:N)
 (rows:N->list (list N)->list (list N)->bool) (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y})
 (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y}).
(* after is the held-file image observed after this successful file-wide
   sync. An uncertain sync has no image and cannot return a prior receipt. *)
Definition fresh disk links even p b x y old roots stamp cursor id cap := let new:=TakeoverReceipt.successor old roots stamp in
 TakeoverReceipt.owner hash disk ctx size rows eqp eqk eqc (attached id cap) links (VolumeCut.version new) even p b x y old roots stamp cursor.
Definition failure live after links even p b x y old roots stamp cursor id cap := if live:bool then match after with None=>Some Barrier|Some disk=>match fresh disk links even p b x y old roots stamp cursor id cap with None=>Some Graph|Some _=>None end end else Some NotOwner.
Definition reply live after links even p b x y old roots stamp cursor id cap := FlushReceipt.receipt (failure live after links even p b x y old roots stamp cursor id cap) (fun _=>Some(VolumeCut.version (TakeoverReceipt.successor old roots stamp))).
Theorem reply_exact live after links even p b x y old roots stamp cursor id cap root : reply live after links even p b x y old roots stamp cursor id cap=inl root <->
 live=true /\ root=Some(VolumeCut.version (TakeoverReceipt.successor old roots stamp)) /\ exists disk es,after=Some disk /\ fresh disk links even p b x y old roots stamp cursor id cap=Some es.
Proof. unfold reply,failure;destruct live,after as [disk|];cbn;try (split;[discriminate|intuition discriminate || intros (_&_&?&?&?&_);discriminate]).
 destruct (fresh _ _ _ _ _ _ _ _ _ _ _ _ _) as [es|] eqn:E;cbn;split;try discriminate;[intros [= <-];repeat split;auto;exists disk,es;auto|intros (_&->&_);reflexivity|intros (_&_&d&v&[= <-]&C);congruence]. split;[discriminate|intros (_&_&d&v&F&_);discriminate]. Qed.
Theorem graph_receipt live after links even p b x y old roots stamp cursor id cap root : let new:=TakeoverReceipt.successor old roots stamp in VolumeCut.version old<VolumeCut.version new ->
 reply live after links even p b x y old roots stamp cursor id cap=inl root -> exists disk es e,
 after=Some disk /\ root=Some(VolumeCut.version new) /\ TakeoverReceipt.mirror p b=Some old /\ TakeoverReceipt.mirror x y=Some new /\
 RootCatalog.load hash disk size ctx roots=Some es /\ Frontier.read_root hash disk ctx size roots=Some cursor /\
 Catalog.lookup id es=Some e /\ Catalog.tag e=Catalog.volume_tag /\ Catalog.capacity e=cap /\
 forall row,In row es -> exists ps,PoolTrace.entry hash disk ctx size rows (SelectedFile.revision new) row=Some ps.
Proof. intros new G H;apply reply_exact in H as (_&->&disk&es&D&F);unfold fresh in F;pose proof F as V;apply (TakeoverReceipt.owner_exact _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in V as (P&Q&_&R);apply TakeoverGraph.reviewed_catalog in R as (v&_&_&_&_&A&_);apply attached_exact in A as (e&I&T&C);apply (TakeoverReceipt.owner_graph _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in F as (Cat&Fr&All);exists disk,es,e;repeat split;auto. Qed.
Theorem failed_sync_no_stale links even p b x y old roots stamp cursor id cap cached :
 FlushReceipt.receipt (failure true None links even p b x y old roots stamp cursor id cap) cached=@inr (option nat) fault Barrier.
Proof. reflexivity. Qed.
End Medium.
