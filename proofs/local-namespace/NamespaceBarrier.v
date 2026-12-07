(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool Arith.PeanoNat.
Require BarrierView TakeoverReceipt TakeoverGraph VolumeCut Frame RootCatalog RootHeader Frontier Catalog FilesystemTrace PoolTrace SelectedFile CrashFileView EditRows.
Import ListNotations.
Definition attached id es := match Catalog.lookup id es with Some e=>(Catalog.tag e=?PoolTrace.code PoolTrace.Filesystem)%N|None=>false end.
Lemma attached_exact id es : attached id es=true <-> exists e,Catalog.lookup id es=Some e /\ Catalog.tag e=PoolTrace.code PoolTrace.Filesystem.
Proof. unfold attached;destruct (Catalog.lookup _ _) as [e|];[rewrite N.eqb_eq;split;[intro T;exists e;auto|intros (?&[= <-]&T);auto]|split;[discriminate|intros (?&?&_);discriminate]]. Qed.
Inductive target := Directory | Pinned (edge:CrashFileView.edge) (cached:CrashFileView.view).
Section Medium.
Variables (seal:RootHeader.octets->RootHeader.octets) (hash:Frame.hash_fn) (ctx:RootHeader.context) (size:N) (equal:forall x y:CrashFileView.view,{x=y}+{x<>y}).
Local Abbreviation m := (RootCatalog.who ctx).
Definition recheck d t := match t with Directory=>true|Pinned e v=>match FilesystemTrace.dry hash d m size (FilesystemTrace.file e) with Some(w,_)=>if equal w v then true else false|None=>false end end.
Lemma pin_exact d e v : recheck d (Pinned e v)=true <-> CrashFileView.open_view hash m size d e=Some v.
Proof. unfold recheck;rewrite FilesystemTrace.file_exact;unfold CrashFileView.open_view,CrashFileView.descriptor;destruct (CrashFileView.root_ref e) as [[k r]|];[|intuition discriminate];destruct (CrashFileView.root_fetch _ _ _ _ _ _ _);[|intuition discriminate];destruct k;cbn [option_map];try destruct (FileMapCanonical.stream_map _ _ _);cbn [option_map];try destruct (forallb _ _);try destruct (equal _ _);intuition congruence. Qed.
(* Full recovery already visited a linked file on the same image. Comparing
   its recovered view avoids a second walk; a detached file has no witness. *)
Definition pin_check d e cached (linked:option CrashFileView.view) := match linked with
 |Some actual=>if equal actual cached then true else false|None=>recheck d (Pinned e cached) end.
Lemma reuse_linked d e cached linked : (forall v,linked=Some v -> CrashFileView.open_view hash m size d e=Some v) -> pin_check d e cached linked=recheck d (Pinned e cached).
Proof. intro H;destruct linked as [v|];[|reflexivity];specialize (H v eq_refl);cbn [pin_check];destruct (equal v cached) as [->|Ne];[symmetry;apply pin_exact,H|];destruct (recheck _ _) eqn:C;auto;apply pin_exact in C;congruence. Qed.
Variables (rows:N->list (list N)->list (list N)->bool) (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}) (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y}) (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N) (id:list N).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation held := (BarrierView.held seal hash ctx size rows eqp eqk eqc links old roots stamp cursor).
Definition barrier (after:option Frame.disk) (t:target) := match
 BarrierView.run seal hash ctx size rows eqp eqk eqc links old roots stamp cursor
 (fun d es=>attached id es && recheck d t) true after with (inr s,true)=>Some s | _=>None end.
Theorem reply_exact after t s : barrier after t=Some s <-> s=BarrierView.stamp tip /\ exists d v,after=Some d /\ held d=Some v /\ attached id (SelectedFile.entries v)=true /\ recheck d t=true.
Proof. unfold barrier;set (r:=BarrierView.run _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _).
 assert (match r with (inr v,true)=>Some v|_=>None end=Some s <-> r=(inr s,true)) as E by (destruct r as [[e|v] []];cbn;intuition congruence).
 rewrite E;unfold r;rewrite BarrierView.exact;split.
 - intros (_&->&d&v&D&H&A);apply Bool.andb_true_iff in A;split;[reflexivity|exists d,v;tauto].
 - intros (->&d&v&D&H&A&T);split;[reflexivity|split;[reflexivity|exists d,v;rewrite A,T;auto]]. Qed.
Theorem recovered_barrier after t g : RootHeader.sized ctx -> VolumeCut.version old<VolumeCut.version tip -> barrier after t=Some g -> exists d es e,after=Some d /\ g=BarrierView.stamp tip /\ RootImage.witnesses seal ctx size d (N.even (RootHeader.generation (RootCatalog.head old))) old tip /\ RootCatalog.load hash d size ctx roots=Some es /\ Frontier.read_root hash d ctx size roots=Some cursor /\ Catalog.lookup id es=Some e /\ Catalog.tag e=PoolTrace.code PoolTrace.Filesystem /\ (forall peer,In peer es -> exists ps,PoolTrace.entry hash d ctx size rows (SelectedFile.revision tip) peer=Some ps) /\ match t with Directory=>True|Pinned edge v=>CrashFileView.open_view hash m size d edge=Some v end.
Proof. intros C G H;apply reply_exact in H as (->&d&v&D&V&A&R);apply attached_exact in A as (e&I&T).
 pose proof (BarrierView.image_witnesses _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ C V) as W.
 destruct (BarrierView.graph _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G V) as (L&F&All).
 exists d,(SelectedFile.entries v),e;destruct t;[auto 12|apply pin_exact in R;auto 12]. Qed.
Theorem lost_detached after e v : (forall d,after=Some d -> CrashFileView.open_view hash m size d e<>Some v) -> barrier after (Pinned e v)=None.
Proof. intro H;destruct (barrier _ _) as [g|] eqn:B;auto;apply reply_exact in B as (_&d&es&D&_&_&R);apply pin_exact in R;exfalso;exact (H _ D R). Qed.
End Medium.
