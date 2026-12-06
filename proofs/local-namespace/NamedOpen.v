(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith.
Require ReadOnlyInode HandleSerial.
(* A name binds the pin to an inode and root placement. Opening a handle
   does not certify the file's contents. A later read checks its own bytes. *)
Definition bind {I A} (lookup:option(option I)) (check:I->option A) :=
 match lookup with None=>None | Some None=>Some None | Some(Some i)=>
 option_map (fun a=>Some(i,a)) (check i) end.
Lemma missing_exact {I A} l (f:I->option A) : bind l f=Some None <-> l=Some None.
Proof. unfold bind; destruct l as [[i|]|];try destruct (f i);cbn;intuition congruence. Qed.
Lemma found_exact {I A} l (f:I->option A) i a : bind l f=Some(Some(i,a)) <-> l=Some(Some i) /\ f i=Some a.
Proof. unfold bind;destruct l as [[j|]|];try destruct (f j) eqn:E;cbn;intuition congruence. Qed.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N)
 (id name:list N) (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool)
 (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots)
 (stamp:RootHeader.octets) (cached:list FileBirth.binding) (file:N->option FilesystemTrace.placement)
 (eqp:forall a b:FilesystemTrace.placement,{a=b}+{a<>b}).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation part := (FileBirth.part_at hash disk ctx size id tip).
Local Abbreviation lookup := (DirectoryObservation.lookup hash disk ctx size id links even p b x y old roots stamp cached name).
Definition target n := match part,file n with Some f,Some a=> match FileBirth.lookup id name f with
 | Some e=>match ReadOnlyInode.place e with Some actual=>if eqp actual a then Some a else None | _=>None end
 | None=>None end | _,_=>None end.
Definition review := bind lookup target.
Theorem refused_absent : VolumeCut.version old<VolumeCut.version tip -> review=Some None ->
 exists f,part=Some f /\ FileBirth.lookup id name f=None /\ FileBirth.named name cached=None.
Proof. intros G R;apply missing_exact in R;eapply DirectoryObservation.confirmed_absence;eauto. Qed.
Theorem pin_binding n a : VolumeCut.version old<VolumeCut.version tip -> review=Some(Some(n,a)) ->
 exists f e,part=Some f /\ cached=DirectoryObservation.bindings f /\ FileBirth.lookup id name f=Some e /\
 CrashFileView.inode e=n /\ ReadOnlyInode.place e=Some a /\ file n=Some a.
Proof. intros G R; apply found_exact in R as (L&T).
 apply (DirectoryObservation.lookup_exact _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in L as (f&F&C&E).
 destruct (FileBirth.lookup id name f) as [e|] eqn:K;cbn in E;try discriminate. injection E as I.
 unfold target in T;rewrite F,K in T;destruct (file n) as [r|] eqn:B;try discriminate;
 destruct (ReadOnlyInode.place e) as [s|] eqn:A;try discriminate;destruct (eqp s r);try discriminate.
 injection T as <-;subst s;exists f,e;auto 8. Qed.
End Medium.
(* Planning a serial cannot change the high-water mark. Install only after a
   present binding and a successful capacity check, never on a refusal. *)
Definition issued {I A} (r:option(option(I*A))) limit bound count last := match r with
 | Some(Some key)=>option_map (fun h=>(key,h)) (HandleSerial.select limit bound count last) | _=>None end.
Theorem issued_exact {I A} r limit bound count last (key:I*A) h :
 issued r limit bound count last=Some(key,h) <-> r=Some(Some key) /\ count<limit /\ last<bound /\ h=S last.
Proof. unfold issued;destruct r as [[k|]|];try (split;[discriminate|intros [H _];discriminate]).
 destruct (HandleSerial.select limit bound count last) as [v|] eqn:E;cbn;split.
 - intros [= <- <-];apply HandleSerial.serial_exact in E;tauto.
 - intros [[= <-] H];apply (proj2 (HandleSerial.serial_exact _ _ _ _ _)) in H;congruence.
 - discriminate.
 - intros [_ H];apply (proj2 (HandleSerial.serial_exact _ _ _ _ _)) in H;congruence. Qed.
