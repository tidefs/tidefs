(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require DirectoryObservation Unlink.
Import ListNotations.
Inductive decision := Integrity | Missing | Stage (inode:N).
(* Fallible reads propagate integrity failure. Absence and a valid target are
   the only normal exits; callers may start staging only on Stage. *)
Definition decide (found:option(option N)) (ready:N->bool) := match found with
 | None=>Integrity |Some None=>Missing |Some(Some n)=>if ready n then Stage n else Integrity end.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N)
 (id name:list N) (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool)
 (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots)
 (stamp:RootHeader.octets) (cached:list FileBirth.binding)
 (files:N -> option (FilesystemTrace.placement * CrashFileView.view))
 (eqp:forall a b:FilesystemTrace.placement,{a=b}+{a<>b})
 (eqv:forall a b:CrashFileView.view,{a=b}+{a<>b}).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation part := (FileBirth.part_at hash disk ctx size id tip).
Local Abbreviation lookup := (DirectoryObservation.lookup hash disk ctx size id links even p b x y old roots stamp cached name).
Local Abbreviation edge f := (FileBirth.lookup id name f).
Local Abbreviation observes := (FileEditReceipt.observed hash disk ctx size eqp eqv).
Local Abbreviation whole := (FileEditBytes.whole hash disk ctx size).
(* Evidence is gathered at the held root before a successor or reservations are requested.
   No other file's contents are required to decide that an unoccupied name is absent. *)
Definition readable n := match files n,part with
 | Some(place,file),Some f=>match edge f with Some e=>
 (CrashFileView.inode e=?n)%N && observes place file e &&
 match whole e with Some _=>true|None=>false end | None=>false end |_,_=>false end.
Definition review := decide lookup readable.
Theorem missing_exact : review=Missing <-> lookup=Some None.
Proof. unfold review,decide;destruct lookup as [[n|]|];try destruct (readable n);intuition discriminate. Qed.
Theorem missing_is_absent : VolumeCut.version old<VolumeCut.version tip -> review=Missing ->
 exists f,part=Some f /\ edge f=None /\ FileBirth.named name cached=None.
Proof. intros G R;apply missing_exact in R;eapply DirectoryObservation.confirmed_absence;eauto. Qed.
Theorem stage_exact n : review=Stage n <-> lookup=Some(Some n) /\ readable n=true.
Proof. unfold review,decide;destruct lookup as [[k|]|];try destruct (readable k) eqn:K;split;try discriminate;try (intros [H A];injection H as <-;congruence);try (intros [H _];discriminate);intros [= <-];auto. Qed.
Theorem target_before_stage n : VolumeCut.version old<VolumeCut.version tip -> review=Stage n ->
 exists f e place file bytes,part=Some f /\ cached=DirectoryObservation.bindings f /\ edge f=Some e /\
 CrashFileView.inode e=n /\ files n=Some(place,file) /\
 (exists k r,CrashFileView.root_ref e=Some(k,r) /\ FilesystemTrace.root e k r=place) /\
 CrashFileView.open_view hash (RootCatalog.who ctx) size disk e=Some file /\ whole e=Some bytes.
Proof. intros G R;apply stage_exact in R as (L&A);apply (DirectoryObservation.lookup_exact _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in L as (f&F&C&E).
 unfold readable in A;rewrite F in A;destruct (files n) as [[place file]|] eqn:K;try discriminate;destruct (edge f) as [e|] eqn:H;try discriminate.
 repeat rewrite andb_true_iff in A;destruct A as [[I O] A];apply N.eqb_eq in I;apply FileEditReceipt.observed_exact in O as [P V];destruct (whole e) as [bytes|] eqn:B;try discriminate;exists f,e,place,file,bytes;repeat split;auto. Qed.
Theorem bad_table : part=None -> review=Integrity.
Proof. intro F;pose proof (DirectoryObservation.bad_metadata_never_empty hash disk ctx size id links even p b x y old roots stamp cached F) as [_ B];unfold review,decide;now rewrite B. Qed.
Theorem unreadable_victim n : lookup=Some(Some n) -> (forall f e,part=Some f -> edge f=Some e -> whole e=None) -> review=Integrity.
Proof. intros L Bad;unfold review,decide;rewrite L;unfold readable;destruct (files n) as [[place file]|];auto;destruct part as [f|] eqn:F;auto;destruct (edge f) as [e|] eqn:E;auto;rewrite (Bad f e eq_refl E), andb_false_r;reflexivity. Qed.
End Medium.
