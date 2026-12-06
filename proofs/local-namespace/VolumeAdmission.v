(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Arith.PeanoNat Bool.Bool Lia.
Require VolumeReceipt VolumePublication VolumeMapWrite VolumeRange VolumeAppend TakeoverReceipt VolumeCut GenesisScan FilesystemTrace Frame RootCatalog RootHeader SelectedFile Frontier Row Catalog PoolTrace.
Import ListNotations.
Inductive write_step (S:Type) := Unchanged (stamp:S) | Stage.
Arguments Unchanged {S}. Arguments Stage {S}.
Definition route {S} (empty:bool) (s:S) := if empty then Unchanged s else Stage.
Definition start_write {S} empty (source:option S) := option_map (route empty) source.
Theorem unchanged_exact {S} empty source (s:S) : start_write empty source=Some (Unchanged s) <-> empty=true /\ source=Some s.
Proof. destruct empty,source;cbn;split;intros;congruence || intuition congruence. Qed.
Theorem stage_exact {S} empty (source:option S) : start_write empty source=Some Stage <-> empty=false /\ exists s,source=Some s.
Proof. destruct empty,source;cbn;split;intros H;try discriminate;try (destruct H as [E _];discriminate).
 - split;[reflexivity|eauto].
 - reflexivity.
 - destruct H as [_ [s H]];discriminate. Qed.

Section BeforeWrites.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (size:N) (ctx:RootHeader.context) (eqe:forall a b:VolumeMapWrite.entry,{a=b}+{a<>b}).
Variables (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N) (id:list N) (cap:N) (cache:list VolumeMapWrite.entry).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation m := (RootCatalog.who ctx).
Definition authority := VolumeReceipt.finish hash disk size ctx eqe links even p b x y old roots stamp cursor id cap cache [].
Definition prior page := VolumeRange.disk_prior hash disk m size cache page (N.to_nat cap).
Definition prepare space page pos input := if authority && space then VolumeRange.plan (prior page) page (N.to_nat cap) pos input else None.
Definition places i := option_map VolumeMapWrite.place (VolumeMapWrite.lookup (N.of_nat i) cache).
Lemma preview_before : Forall (fun e=>Row.fits (VolumeMapWrite.row e)) cache -> VolumePublication.preview eqe hash disk size cursor ctx roots id cap cache []=true ->
 forall i q,places i=Some q -> (FilesystemTrace.address q<cursor)%N.
Proof. intros Fit;unfold VolumePublication.preview;destruct (VolumeMapWrite.selected _ _ _ _ _ _) as [[[capacity r] bytes]|];try discriminate.
 rewrite !Bool.andb_true_iff;intros [[_ S] _] i q;unfold places,VolumeMapWrite.lookup;destruct (find _ cache) as [e|] eqn:E;try discriminate;intros [= <-].
 unfold VolumeMapWrite.source in S;destruct (VolumeMapWrite.pack _ _ _ _ _ _ _) as [code|] eqn:Pack;try discriminate;apply VolumeMapWrite.pack_exact in Pack as (_&_&_&All&_);auto.
 apply find_some in E as [I _];exact (proj2 (proj1 (Forall_forall _ _) All e I)). Qed.
Theorem prepared_source space page pos input us : VolumeCut.version old<VolumeCut.version tip -> Forall (fun e=>Row.fits (VolumeMapWrite.row e)) cache -> prepare space page pos input=Some us ->
 space=true /\ TakeoverReceipt.gather links (VolumeCut.version tip) even p b x y=GenesisScan.Retained [old;tip] /\
 Frontier.read_root hash disk ctx size roots=Some cursor /\ (forall i q,places i=Some q -> (FilesystemTrace.address q<cursor)%N) /\ exists es,
 RootCatalog.load hash disk size ctx roots=Some es /\ VolumePublication.mapped hash disk size ctx es (SelectedFile.revision tip) id=Some cache /\ VolumeRange.plan (prior page) page (N.to_nat cap) pos input=Some us.
Proof. intros G Fit;unfold prepare;destruct (_ && _) eqn:E;try discriminate;intro Plan;apply Bool.andb_true_iff in E as [A S];unfold authority in A;apply (VolumeReceipt.final_root _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in A as (Scan&_&_&F&V).
 destruct (VolumePublication.preview_catalog _ _ _ _ _ _ _ _ _ _ _ Fit V) as (es&C&M&_);split;auto;split;auto;split;auto;split;[now apply preview_before|exists es;auto]. Qed.
(* On failed admission the write continuation is not entered. Once entered,
   later errors may leave media changed; this is not a rollback theorem. *)
Definition start {A} space page pos input (stage:VolumeAppend.blocks->A) := option_map stage (prepare space page pos input).
Theorem no_start {A} space page pos input (stage:VolumeAppend.blocks->A) : authority=false \/ space=false \/ VolumeRange.plan (prior page) page (N.to_nat cap) pos input=None -> start space page pos input stage=None.
Proof. unfold start,prepare;destruct authority,space;cbn [andb option_map];intros [H|[H|H]];try discriminate;try reflexivity;now rewrite H. Qed.
Theorem staged_past_frontier space page pos input us g t replies after last ps : VolumeCut.version old<VolumeCut.version tip -> Forall (fun e=>Row.fits (VolumeMapWrite.row e)) cache -> prepare space page pos input=Some us ->
 VolumeAppend.stage hash size id g t replies cursor disk us=Some(after,last,ps) -> exists bound,Frontier.read_root hash disk ctx size roots=Some bound /\ (forall a,(a<bound)%N -> after a=disk a) /\ last=(bound+N.of_nat(length us)*Frame.block)%N /\ forall i q,places i=Some q -> after (FilesystemTrace.address q)=disk (FilesystemTrace.address q).
Proof. intros G F P W;destruct (prepared_source _ _ _ _ _ G F P) as (_&_&B&Old&_);destruct (VolumeAppend.prefix_unchanged _ _ _ _ _ _ _ _ _ _ _ _ W) as [Keep End];exists cursor;split;[exact B|];split;[exact Keep|];split;[exact End|intros i q H;apply Keep;exact (Old i q H)]. Qed.
(* An empty request needs neither allocation space nor a successor generation.
   It is a read of the held write source, not a flush or a new publication. *)
Definition observation := if authority then Some tip else None.
Theorem observed_source r : VolumeCut.version old<VolumeCut.version tip -> observation=Some r ->
 r=tip /\ TakeoverReceipt.mirror p b=Some old /\ TakeoverReceipt.mirror x y=Some tip /\
 Frontier.read_root hash disk ctx size roots=Some cursor /\
 VolumePublication.preview eqe hash disk size cursor ctx roots id cap cache []=true.
Proof. intros G;unfold observation;destruct authority eqn:A;[|discriminate]. intros [= <-]. unfold authority in A.
 apply (VolumeReceipt.final_root _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in A as (_&P&B&F&M);auto. Qed.
Theorem unchanged_observation r : start_write true observation=Some (Unchanged r) <-> observation=Some r.
Proof. rewrite unchanged_exact;intuition. Qed.
End BeforeWrites.
