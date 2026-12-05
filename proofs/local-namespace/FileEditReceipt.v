(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require TakeoverReceipt TakeoverGraph FileEditAdmission LinkedRows NamespacePath CrashFileView Frame Frontier PoolTrace RootCatalog RootHeader VolumeCut SelectedFile PinRefresh FilesystemTrace.
Import ListNotations.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N)
 (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}) (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y}) (eqv:forall x y:CrashFileView.view,{x=y}+{x<>y})
 (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N) (id:list N) (n:N) (place:FilesystemTrace.placement) (fresh:CrashFileView.view).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation m := (RootCatalog.who ctx).
Local Abbreviation load := (RootCatalog.load hash disk size ctx).
Local Abbreviation valid := (PoolTrace.validate hash disk ctx size LinkedRows.gate eqp eqk eqc).
Local Abbreviation select := (FileEditAdmission.select hash disk size ctx tip id n).
Local Abbreviation owned := (TakeoverReceipt.owner hash disk ctx size LinkedRows.gate eqp eqk eqc (fun _=>true) links (VolumeCut.version tip) even p b x y old roots stamp cursor).
Definition observed e := match CrashFileView.root_ref e,CrashFileView.open_view hash m size disk e with
 |Some(k,r),Some v=>if eqp (FilesystemTrace.root e k r) place then if eqv v fresh then true else false else false|_,_=>false end.
Lemma observed_exact e : observed e=true <-> (exists k r,CrashFileView.root_ref e=Some(k,r) /\ FilesystemTrace.root e k r=place) /\ CrashFileView.open_view hash m size disk e=Some fresh.
Proof. unfold observed;destruct (CrashFileView.root_ref e) as [[k r]|];[|split;[discriminate|intros [(k&r&H&_) _];discriminate]]. destruct (CrashFileView.open_view _ _ _ _ _) as [v|];[|intuition discriminate]. destruct (eqp (FilesystemTrace.root e k r) place),(eqv v fresh);split;try discriminate;try (intros [(k'&r'&E&X) H];injection E as <- <-;congruence). intros _;split;[exists k,r;auto|congruence]. Qed.
Definition confirm := match owned,select with Some _,Some e=>observed e|_,_=>false end.
Theorem matching_edit : confirm=true <-> (exists es,owned=Some es) /\ exists e,select=Some e /\ (exists k r,CrashFileView.root_ref e=Some(k,r) /\ FilesystemTrace.root e k r=place) /\ CrashFileView.open_view hash m size disk e=Some fresh.
Proof. unfold confirm;destruct owned as [es|],select as [e|];split;try discriminate;try (intros [(q&H) (?&S&_)];discriminate);[intro H;split;[eauto|exists e;split;auto;now apply observed_exact]|intros [_ (e'&[= <-]&R&V)];apply observed_exact;auto]. Qed.
Theorem recoverable_edit : VolumeCut.version old<VolumeCut.version tip -> confirm=true ->
 TakeoverReceipt.mirror p b=Some old /\ TakeoverReceipt.mirror x y=Some tip /\ Frontier.read_root hash disk ctx size roots=Some cursor /\
 (exists v,SelectedFile.recover hash disk ctx size valid [old;tip]=Some v /\ SelectedFile.source v=tip) /\
 (exists e,select=Some e /\ forall off len,CrashFileView.observe hash m size disk e off len=RecoveredRead.clipped hash disk m size (CrashFileView.dataset e) (CrashFileView.inode e) (CrashFileView.chunks fresh) (CrashFileView.eof fresh) off len).
Proof. intros G H;apply matching_edit in H as [(es&O) (e&S&R&V)];apply (TakeoverReceipt.owner_exact _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in O as (P&Q&_&Graph);apply TakeoverGraph.reviewed_catalog in Graph as (v&Rec&Tip&_&F&_);repeat split;auto;[eauto|exists e;split;auto;intros;unfold CrashFileView.observe;now rewrite V]. Qed.
Theorem retained_during_edit bad es env : VolumeCut.version old<VolumeCut.version tip -> In bad [old;tip] -> load (RootCatalog.roots bad)=Some es -> In env es -> PoolTrace.entry hash disk ctx size LinkedRows.gate (SelectedFile.revision bad) env=None -> confirm=false.
Proof. intros G B Cat I Dam;destruct confirm eqn:C;auto;apply matching_edit in C as [(xs&O) _];apply (TakeoverReceipt.owner_exact _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in O as (_&_&_&R);destruct B as [<-|[<-|[]]];[change [old;tip] with ([]++old::[tip]) in R|change [old;tip] with ([old]++tip::[]) in R];erewrite TakeoverGraph.retained_failure in R by eauto;discriminate. Qed.
(* A published label is not a successful edit result. Only the receipt may
   authorize replacing the cached catalog or changing an existing handle. *)
Definition outcome (label_ok:bool) := if label_ok && confirm then PinRefresh.Returned else PinRefresh.Failed.
Theorem refresh_iff ok : outcome ok=PinRefresh.Returned <-> ok=true /\ confirm=true.
Proof. unfold outcome;destruct ok,confirm;cbn;intuition congruence. Qed.
Theorem failed_pins {S I D R:Type} eqr root prior (data:D) (pins:list (@PinRefresh.binding S I D)) ok : ok=false \/ confirm=false -> @PinRefresh.edited S I D R eqr root (outcome ok) prior data pins=pins.
Proof. unfold outcome;destruct ok,confirm;cbn;intuition discriminate. Qed.
End Medium.
