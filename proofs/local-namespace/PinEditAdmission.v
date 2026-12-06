(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require DetachedPin ReadOnlyInode.
Import ListNotations.
(* A normal refusal is not an integrity failure. Neither one may authorize
   staging an edit; only the integrity failure fences this writer. *)
Inductive cache_state := Absent | SameFile | DifferentFile.
Inductive step := CheckLayout | Refuse | Fence.
Definition choose origin cache := match origin,cache with
 | PinObservation.Linked,SameFile=>CheckLayout
 | PinObservation.Detached,Absent=>Refuse
 | _,_=>Fence end.
Inductive decision := AllowEdit | Unsupported | Integrity.
Definition decide origin cache (sealed layout:bool) :=
 if sealed then match choose origin cache with
 | CheckLayout=>if layout then AllowEdit else Integrity
 | Refuse=>Unsupported | Fence=>Integrity end else Integrity.
Lemma refusal_exact origin cache sealed layout : decide origin cache sealed layout=Unsupported <->
 origin=PinObservation.Detached /\ cache=Absent /\ sealed=true.
Proof. destruct origin,cache,sealed,layout;cbn;intuition discriminate. Qed.
Lemma permission_exact origin cache sealed layout : decide origin cache sealed layout=AllowEdit <->
 origin=PinObservation.Linked /\ cache=SameFile /\ sealed=true /\ layout=true.
Proof. destruct origin,cache,sealed,layout;cbn;intuition discriminate. Qed.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N) (id:list N) (n:N)
 (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}) (place:FilesystemTrace.placement)
 (eqv:forall x y:CrashFileView.view,{x=y}+{x<>y}) (file:CrashFileView.view)
 (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool)
 (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation head := (VolumeCut.version tip).
Local Abbreviation binding := (PinObservation.binding hash disk ctx size id n eqp place links even p b x y old roots stamp).
Local Abbreviation part := (FileBirth.part_at hash disk ctx size id tip).
Local Abbreviation row f := (FileEditScope.find_inode n (FileBirth.ir f)).
Local Abbreviation edge f r := (NamespacePath.edge id (Row.revision (FileBirth.tab f)) r).
Local Abbreviation layout := (ReadOnlyInode.layout hash disk ctx size).
Definition map_checked := match part with None=>false | Some f=>match row f with None=>false|Some r=>
 match layout (edge f r) with Some v=>if eqv v file then true else false|None=>false end end end.
Lemma map_exact : map_checked=true <-> exists f r,part=Some f /\ row f=Some r /\ layout (edge f r)=Some file.
Proof. unfold map_checked;destruct part as [f|];[destruct (row f) as [r|] eqn:R|];try (split;[discriminate|intros (?&?&H&K&_);congruence]).
 destruct (layout _) as [v|] eqn:L;try destruct (eqv v file);split;try discriminate;try (intros (?&?&[= <-]&K&E);congruence);intros;subst;eauto. Qed.
Variable seal:option (@DetachedPin.seal FilesystemTrace.placement).
Definition review cache := match binding with None=>Integrity |Some o=>
 let linked:=match o with PinObservation.Linked=>true|_=>false end in
 decide o cache (DetachedPin.gate eqp linked head place seal) map_checked end.
Theorem refused cache : review cache=Unsupported <-> binding=Some PinObservation.Detached /\ cache=Absent /\ exists g,seal=Some(g,place) /\ g<=head.
Proof. unfold review;destruct binding as [o|];[rewrite refusal_exact;destruct o;[intuition discriminate|rewrite DetachedPin.absent_needs_seal;intuition congruence]|intuition discriminate]. Qed.
Theorem confirmed_cut cache log : VolumeCut.version old<head -> DetachedPin.history eqp log seal -> review cache=Unsupported ->
 TakeoverReceipt.mirror p b=Some old /\ TakeoverReceipt.mirror x y=Some tip /\
 (exists f,part=Some f /\ row f=None /\ forall d,In d (FileBirth.ds f)->NamespacePath.birth d<>n) /\
 exists g,In(g,place) log /\ g<=head.
Proof. intros G H R;apply refused in R as (B&_&g&S&A);apply (PinObservation.checked _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in B as (_&P&Q&f&F&N).
 split;auto;split;auto;split;[exists f;repeat split;auto;eapply PinObservation.detached_has_no_name;eauto|exists g;split;auto;eapply DetachedPin.provenance;eauto]. Qed.
Theorem authorized cache : VolumeCut.version old<head -> review cache=AllowEdit ->
 cache=SameFile /\ seal=None /\ TakeoverReceipt.mirror p b=Some old /\ TakeoverReceipt.mirror x y=Some tip /\
 exists f r k v,part=Some f /\ row f=Some r /\ CrashFileView.root_ref (edge f r)=Some(k,v) /\ FilesystemTrace.root (edge f r) k v=place /\ layout (edge f r)=Some file.
Proof. intros G;unfold review;destruct binding as [o|] eqn:B;try discriminate;intro A;apply permission_exact in A as (->&C&S&M);apply DetachedPin.linked_never_uses_seal in S;apply map_exact in M as (h&r&F&R&L).
 apply (PinObservation.checked _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in B as (_&P&Q&f&F'&r'&k&v&R'&K&V);assert (h=f) by congruence;subst h;assert (r'=r) by congruence;subst r';repeat split;auto;exists f,r,k,v;auto. Qed.
Theorem unreadable_fences cache : part=None -> review cache=Integrity.
Proof. intro F;unfold review;rewrite (PinObservation.unreadable_not_detached _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ F);reflexivity. Qed.
End Medium.
