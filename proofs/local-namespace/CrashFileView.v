(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Bool.Bool Lia.
Require RootPublication WriterSchedule EditPublication Frame Row Catalog FileKey FileRevision FileMapWire FileMapCanonical EditRows FileLength RecoveredRead.
Import ListNotations.

(* Input from the inode row of the chosen catalog. Never take the role,
   inode, revision, or ordinal of the expected root key from a child frame. *)
Record edge := E { dataset:list N; inode:N; table:N; ref_bytes:list N }.
Definition root_kind b := let tag:=Row.slice Row.ref_fields b Row.Kind in
 if Frame.equal tag (Row.put 4 (Frame.code Frame.Data)) then Some Frame.Data else
 if Frame.equal tag (Row.put 4 (Frame.code Frame.Metadata)) then Some Frame.Metadata else None.
Definition root_ref e := match root_kind (ref_bytes e) with None=>None | Some k=>
 match Catalog.ref_decode (table e) (N.of_nat FileMapWire.max) (Frame.code k) (ref_bytes e) with None=>None | Some r=>
 match FileRevision.check (N.to_nat (inode e)) (N.to_nat (Row.revision r)) (N.to_nat (table e)) with
 | FileRevision.Admit=>Some (k,r) | _=>None end end end.
Inductive view := Direct (r:Row.row) | Indirect (cs:list FileMapWire.desc).
Definition chunks v := match v with Direct r=>[EditRows.Data r] | Indirect cs=>cs end.
Definition eof v := match v with Direct r=>N.to_nat (Row.payload_len r) | Indirect cs=>FileLength.reported FileMapWire.max (map RecoveredRead.width cs) end.
Definition below limit (c:FileMapWire.desc) := match c with EditRows.Hole _=>True | EditRows.Data r=>(Row.offset r<limit)%N end.
Definition overlay (old suffix:Frame.disk) limit : Frame.disk := fun a=>if (a<?limit)%N then old a else suffix a.
Section Medium.
Variables (hash:Frame.hash_fn) (m:Frame.member) (size:N).
Definition root_fetch raw e k r := Frame.read_frame hash raw m size m (Row.allocation r) (Row.offset r)
 (Frame.Ref (Frame.K k (FileKey.file_object (inode e)) (Row.revision r) 0 (dataset e)) (N.to_nat (Row.payload_len r)) (Row.digest r)).
Definition descriptor raw e := match root_ref e with None=>None | Some (k,r)=>
 match root_fetch raw e k r with None=>None | Some bytes=>match k with Frame.Data=>Some (Direct r)
 | Frame.Metadata=>option_map Indirect (FileMapCanonical.stream_map (N.to_nat (inode e)) (Row.revision r) bytes) end end end.
Definition child raw e := RecoveredRead.fetch hash raw m size (dataset e) (inode e).
Definition readable raw e c := match c with EditRows.Hole _=>true | EditRows.Data r=>match child raw e r with None=>false | Some _=>true end end.
Definition open_view raw e := match descriptor raw e with Some v=>match v with Direct _=>Some v | Indirect cs=>
 if forallb (readable raw e) cs then Some v else None end | None=>None end.
Definition observe raw e off size' := match open_view raw e with Some v=>
 RecoveredRead.clipped hash raw m size (dataset e) (inode e) (chunks v) (eof v) off size' | None=>None end.
Lemma child_local d d' e r : d (Row.offset r)=d' (Row.offset r) -> child d e r=child d' e r.
Proof. unfold child,RecoveredRead.fetch,Frame.read_frame; now intros ->. Qed.
Lemma root_local d d' e k r : d (Row.offset r)=d' (Row.offset r) -> root_fetch d e k r=root_fetch d' e k r.
Proof. unfold root_fetch,Frame.read_frame; now intros ->. Qed.
Lemma verify_local d d' e cs : (forall r,In (EditRows.Data r) cs -> d (Row.offset r)=d' (Row.offset r)) ->
 forallb (readable d e) cs=forallb (readable d' e) cs.
Proof. induction cs as [|[r|w] cs IH]; intro H; cbn [forallb readable]; auto.
 - fold (child d e r) (child d' e r); rewrite (child_local d d' e r (H r (or_introl eq_refl))),IH; auto. intros; apply H; now right.
 - apply IH. intros; apply H; now right. Qed.
Lemma bytes_local d d' e cs : (forall r,In (EditRows.Data r) cs -> d (Row.offset r)=d' (Row.offset r)) ->
 flat_map (RecoveredRead.logical_bytes hash d m size (dataset e) (inode e)) cs=
 flat_map (RecoveredRead.logical_bytes hash d' m size (dataset e) (inode e)) cs.
Proof. induction cs as [|[r|w] cs IH]; intro H; cbn [flat_map RecoveredRead.logical_bytes]; auto.
 - fold (child d e r) (child d' e r); rewrite (child_local d d' e r (H r (or_introl eq_refl))),IH; auto. intros; apply H; now right.
 - rewrite IH; auto. intros; apply H; now right. Qed.
Definition old_closed old limit e := (forall k r,root_ref e=Some (k,r) -> (Row.offset r<limit)%N) /\
 forall v,descriptor old e=Some v -> Forall (below limit) (chunks v).
Theorem suffix_invisible old tail lim e off count : old_closed old lim e ->
 observe (overlay old tail lim) e off count=observe old e off count.
Proof. intros [Root Refs]. assert (D:descriptor (overlay old tail lim) e=descriptor old e).
 { unfold descriptor; destruct (root_ref e) as [[k r]|] eqn:E; [|reflexivity]. rewrite (root_local _ old); [reflexivity|].
   unfold overlay; now rewrite (proj2 (N.ltb_lt _ _) (Root _ _ eq_refl)). }
 unfold observe,open_view; rewrite D. destruct (descriptor old e) as [v|] eqn:E; [|reflexivity].
 specialize (Refs _ eq_refl). assert (C:forall r, In (EditRows.Data r) (chunks v) -> overlay old tail lim (Row.offset r)=old (Row.offset r)).
 { intros r H. apply (proj1 (Forall_forall _ _)) with (x:=EditRows.Data r) in Refs; auto. unfold overlay; now rewrite (proj2 (N.ltb_lt _ _) Refs). }
 pose proof (bytes_local _ _ e _ C) as B. destruct v as [r|cs]; [|cbn [chunks] in C; rewrite (verify_local _ _ e _ C); destruct (forallb _ _); [|reflexivity]].
 all: unfold RecoveredRead.clipped; rewrite !RecoveredRead.range_exact,B; reflexivity. Qed.
Definition selected (roots:nat->option edge) raw g off count := match g with None=>None | Some n=>
 match roots n with None=>None | Some e=>observe raw e off count end end.
Inductive cut := Appends (suffix:Frame.disk) | Labels (atcut:WriterSchedule.stop) (backup primary:RootPublication.outcome).
Definition disk_at old new limit c := overlay old (match c with Appends suffix=>suffix | Labels _ _ _=>new end) limit.
Definition labels_at d c := match c with Appends _=>d | Labels t po bo=>WriterSchedule.image d (S (RootPublication.highest d))
 (WriterSchedule.stopped WriterSchedule.publication t) po bo end.
Theorem crash_range roots d old new lim before after c off count :
 RootPublication.mirrored d (RootPublication.highest d) -> roots (RootPublication.highest d)=Some before ->
 roots (S (RootPublication.highest d))=Some after -> old_closed old lim before ->
 let g:=RootPublication.select (labels_at d c) in
 let result:=selected roots (disk_at old new lim c) g off count in
 (g=None /\ result=None) \/ (g=Some (RootPublication.highest d) /\ result=observe old before off count) \/
 (g=Some (S (RootPublication.highest d)) /\ result=observe (overlay old new lim) after off count).
Proof. intros Mir O A Closed; cbv zeta. destruct (RootPublication.select _) as [g|] eqn:G; [right|now left].
 destruct c as [tail|t po bo]; cbn [labels_at disk_at] in *.
 - apply RootPublication.select_highest in G; subst. left; split; [reflexivity|unfold selected; rewrite O; now apply suffix_invisible].
 - destruct (proj1 (EditPublication.selected_file_generations _ _ _ _ _ Mir G)) as [Equal | Equal]; subst g; unfold selected; rewrite ?O,?A.
   + left; split; [reflexivity|now apply suffix_invisible].
   + right; split; reflexivity. Qed.
Theorem selected_bad_child roots raw g e cs r off count : roots g=Some e -> descriptor raw e=Some (Indirect cs) ->
 In (EditRows.Data r) cs -> child raw e r=None -> selected roots raw (Some g) off count=None.
Proof. intros E D I Bad; unfold selected; rewrite E; unfold observe,open_view; rewrite D.
 destruct (forallb _ _) eqn:OK; [|reflexivity]. apply (proj1 (forallb_forall _ _)) with (x:=EditRows.Data r) in OK; auto.
 unfold readable in OK; rewrite Bad in OK; discriminate. Qed.
End Medium.

Require EditReadback StagedMap EditBytes EditReuse SparseRead.
Theorem root_edge_exact e k r : root_ref e=Some (k,r) -> Row.ordinal r=0%N /\
 Row.kind r=Frame.code k /\ (inode e<=Row.revision r<=table e)%N.
Proof. unfold root_ref; destruct (root_kind _) as [t|]; try discriminate.
 destruct (Catalog.ref_decode _ _ _ _) as [p|] eqn:C; try discriminate.
 destruct (FileRevision.check _ _ _) eqn:B; try discriminate. intros [= <- <-].
 apply Catalog.ref_decode_exact in C as [_ [<- V]]. apply FileRevision.window_exact in B.
 unfold Catalog.valid in V; split; [reflexivity|intuition lia]. Qed.

(* The tip's view comes from opening its inode edge on the complete medium.
   Relate that view to the edit, not to an assumed value of the range read. *)
Theorem crash_edit_bytes hash m sz roots d old suffix limit e0 e1 c off count
 len old_count start span op input prior old_bytes persist v :
 let complete:=overlay old suffix limit in
 RootPublication.mirrored d (RootPublication.highest d) -> roots (RootPublication.highest d)=Some e0 ->
 roots (S (RootPublication.highest d))=Some e1 -> old_closed hash m sz old limit e0 ->
 open_view hash m sz complete e1=Some v -> eof v=len ->
 (op=EditBytes.Write -> length input=span) ->
 (forall i, EditReadback.load (child hash m sz old e1) (prior i)=Some (old_bytes i)) ->
 (forall i r, StagedMap.path len start span op prior i=EditReuse.Retain -> prior i=Some r -> complete (Row.offset r)=old (Row.offset r)) ->
 (forall i bs r, persist i bs=Some r -> child hash m sz complete e1 r=Some bs) ->
 StagedMap.stage len old_count start span op input prior old_bytes persist=Some (chunks v) ->
 let g:=RootPublication.select (labels_at d c) in
 let result:=selected hash m sz roots (disk_at old suffix limit c) g off count in
 (g=None /\ result=None) \/ (g=Some (RootPublication.highest d) /\ result=observe hash m sz old e0 off count) \/
 (g=Some (S (RootPublication.highest d)) /\ result=Some (SparseRead.slice off count (EditReadback.intended len start span op input old_bytes))).
Proof. intros complete Mir Old New Bound Open Len Input Source Kept Fresh Stage; cbv zeta.
 destruct (crash_range hash m sz roots d old suffix limit e0 e1 c off count Mir Old New Bound) as [NoneSel|[OldSel|[G R]]]; auto.
 right; right; split; [exact G|]. rewrite R. unfold observe; fold complete; rewrite Open,Len.
 eapply EditReadback.read_edited_range; eassumption. Qed.
