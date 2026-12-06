(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require PinObservation HardLink.
Import ListNotations.
Definition bindings f := FileBirth.names (FileBirth.ds f).
Definition answer q ns := option_map snd (FileBirth.named q ns).
(* Even an absent name is an answer only AFTER the table keys and complete
   set of directory rows have been authenticated. No file payload is needed. *)
Lemma binds_edge id q f : LinkedRows.gate (Row.revision (FileBirth.dr f)) (FileBirth.ds f) (FileBirth.ir f)=true ->
 answer q (bindings f)=option_map CrashFileView.inode (FileBirth.lookup id q f).
Proof. intro G;rewrite HardLink.lookup_bindings;unfold HardLink.from_bindings,answer,bindings;
 destruct (FileBirth.named q (FileBirth.names (FileBirth.ds f))) as [[name n]|] eqn:N;[|reflexivity].
 apply find_some in N as [M _];apply in_map_iff in M as (d&E&D);injection E as Name Birth.
 apply LinkedRows.linked_exact in G as (U&Each&_);destruct (Each _ D) as (r&(I&K)&_).
 unfold FileEditScope.find_inode;rewrite <-Birth,<-K,(LinkedRows.find_key _ _ N.eqb_eq _ _ U I);cbn;congruence. Qed.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N) (id:list N)
 (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool)
 (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation scan := (TakeoverReceipt.gather links (VolumeCut.version tip) even p b x y).
Local Abbreviation part := (FileBirth.part_at hash disk ctx size id tip).
Definition read_names cached := match scan with GenesisScan.Retained _=>if TakeoverReceipt.pair_ok p b old && TakeoverReceipt.pair_ok x y tip then match part with
 |Some f=>if list_eq_dec FileBirth.eqbind cached (bindings f) then Some (bindings f) else None|None=>None end else None|_=>None end.
Theorem listed cached ns : VolumeCut.version old<VolumeCut.version tip -> read_names cached=Some ns -> scan=GenesisScan.Retained [old;tip] /\ TakeoverReceipt.mirror p b=Some old /\ TakeoverReceipt.mirror x y=Some tip /\ cached=ns /\ exists f,part=Some f /\ ns=bindings f /\ forall q,answer q ns=option_map CrashFileView.inode (FileBirth.lookup id q f).
Proof. intros G;unfold read_names;destruct scan as [err|rs] eqn:S;try discriminate;destruct (_ && _) eqn:J;try discriminate;apply andb_true_iff in J as [P Q];pose proof (TakeoverReceipt.gathered _ _ _ _ _ _ _ _ _ _ G P Q S) as ->;apply TakeoverReceipt.pair_ok_exact in P,Q;destruct part as [f|] eqn:F;try discriminate;destruct (list_eq_dec _ _ _) as [->|];try discriminate;intros [= <-];repeat split;auto;exists f;repeat split;auto;intro q;apply binds_edge;eapply PinObservation.linked_names;exact F. Qed.
Definition lookup cached q := option_map (answer q) (read_names cached).
Theorem lookup_exact cached q out : VolumeCut.version old<VolumeCut.version tip -> lookup cached q=Some out -> exists f,part=Some f /\ cached=bindings f /\ option_map CrashFileView.inode (FileBirth.lookup id q f)=out.
Proof. intros G;unfold lookup;destruct (read_names _) as [ns|] eqn:R;try discriminate;intros [= <-];apply (listed _ _ G) in R as (_&_&_&->&f&F&->&A);exists f;auto. Qed.
Theorem confirmed_absence cached q : VolumeCut.version old<VolumeCut.version tip -> lookup cached q=Some None -> exists f,part=Some f /\ FileBirth.lookup id q f=None /\ FileBirth.named q cached=None.
Proof. intros G A;apply (lookup_exact _ _ _ G) in A as (f&F&C&E);exists f;split;auto;pose proof (binds_edge id q f (PinObservation.linked_names _ _ _ _ _ _ _ _ _ F)) as B;rewrite <-C,E in B;unfold answer in B;destruct (FileBirth.lookup _ _ _), (FileBirth.named _ _);intuition discriminate. Qed.
Theorem bad_metadata_never_empty cached : part=None -> read_names cached=None /\ forall q,lookup cached q=None.
Proof. intro F;assert (R:read_names cached=None) by (unfold read_names;destruct scan;auto;destruct (_ && _);auto;rewrite F;reflexivity);split;auto;intro q;unfold lookup;now rewrite R. Qed.
End Medium.
