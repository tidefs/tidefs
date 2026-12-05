(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Bool.Bool Lia.
Require Import FileMapWire FileMapCanonical.
Require FileKey FileLength EditRows SparseRow SparseRead FileRevision Frame Row Catalog.
Import ListNotations.

Definition width (c:desc) := match c with EditRows.Hole w=>w | EditRows.Data r=>N.to_nat (Row.payload_len r) end.
Lemma decode_span birth parent i last b c : decode_slot birth parent i last b=Some c ->
 span (N.of_nat max) last (N.of_nat (width c))=true.
Proof. unfold decode_slot; cbv zeta; destruct (SparseRow.classify (unpack b)) eqn:C; try discriminate.
 - unfold SparseRow.decode_hole. rewrite C. destruct (SparseRow.length_ok _ _ _) eqn:L; try discriminate.
   intros [= <-]; unfold span; cbn [width]; now rewrite N2Nat.id.
 - destruct (Catalog.ref_decode _ _ _ _) as [r|]; try discriminate.
   destruct (FileRevision.check _ _ _); try discriminate. destruct (span _ _ _) eqn:L; try discriminate.
   intros [= <-]; cbn [width position Row.payload_len]; now rewrite N2Nat.id. Qed.
Lemma accepted_widths birth parent i rs cs : read_slots birth parent i rs=Some cs ->
 FileLength.accepted_rows max (map width cs)=true.
Proof. revert i cs; induction rs as [|r rs IH]; intros i cs; cbn [read_slots]; [intros [= <-]; reflexivity|].
 destruct (decode_slot _ _ _ _ _) as [c|] eqn:C; try discriminate.
 destruct (read_slots _ _ _ _) as [xs|] eqn:E; try discriminate. intros [= <-].
 cbn [map FileLength.accepted_rows]; rewrite (IH _ _ E),Bool.andb_true_r.
 apply decode_span in C. pose proof (read_count _ _ _ _ _ E) as L.
 destruct rs,xs; try discriminate; exact C. Qed.
Theorem recovered_shape birth parent b cs : stream_map birth parent b=Some cs -> FileLength.admitted max (map width cs).
Proof. rewrite stream_exact; intro D; apply accepted_leaf_exact in D as [rs [_ [_ [_ [R F]]]]].
 split; [destruct cs;discriminate|eapply accepted_widths,R]. Qed.

Definition file_ref dataset inode r :=
 Frame.Ref (Frame.K Frame.Data (FileKey.file_object inode) (Row.revision r) (Row.ordinal r) dataset)
   (N.to_nat (Row.payload_len r)) (Row.digest r).
Section Reader.
Context (hash:Frame.hash_fn) (disk:Frame.disk) (member:Frame.member) (member_size:N) (dataset:list N) (inode:N).
Definition fetch r := Frame.read_frame hash disk member member_size member (Row.allocation r) (Row.offset r) (file_ref dataset inode r).
Theorem fetch_width r p : fetch r=Some p -> length p=width (EditRows.Data r).
Proof. unfold fetch,Frame.read_frame; destruct (forallb _ _); try discriminate.
 destruct (disk _) as [b|]; try discriminate. intros H. apply Frame.verify_checks in H as [L [B [_ [_ [_ ->]]]]].
 unfold Frame.take, Frame.body; rewrite length_firstn,length_skipn,L. apply Nat.min_l,B. Qed.
Theorem fetched_image r p : Frame.layout member_size -> Frame.typed (Frame.identity (file_ref dataset inode r)) -> fetch r=Some p ->
 exists b, disk (Row.offset r)=Some b /\ b=Frame.image (Frame.identity (file_ref dataset inode r)) p /\ hash b=Row.digest r.
Proof. intros L T H. unfold fetch in H. apply (Frame.member_read_exact _ _ _ _ _ _ _ _ _ L T) in H.
 destruct H as (_&_&_&_&_&b&D&_&_&E&Hash); exists b; auto. Qed.
(* For a failed frame, the logical file contains one fault per declared byte,
   not a short read, and not a run of zeros. *)
Definition logical_bytes c := match c with EditRows.Hole w=>repeat (Some 0%N) w | EditRows.Data r=>
 match fetch r with Some p=>map (@Some N) p | None=>repeat None (width c) end end.
Definition realize c : @SparseRead.chunk N := match c with EditRows.Hole w=>SparseRead.Hole w | EditRows.Data r=>
 match fetch r with Some p=>SparseRead.Frame true p | None=>SparseRead.Frame false (repeat 0%N (width c)) end end.
Lemma width_realize c : SparseRead.width (realize c)=width c.
Proof. destruct c as [r|w]; [|reflexivity]; cbn [realize]; destruct (fetch r) eqn:E; cbn [SparseRead.width];
 [eapply fetch_width,E|apply repeat_length]. Qed.
Lemma observe_realize c : SparseRead.observed 0%N (realize c)=logical_bytes c.
Proof. destruct c as [r|w]; [|reflexivity]; cbn [realize logical_bytes]; destruct (fetch r); cbn [SparseRead.observed];
 [reflexivity|now rewrite repeat_length]. Qed.
Definition try_piece c off n := match n with 0=>Some [] | S _=>match c with EditRows.Hole _=>Some (repeat 0%N n)
 | EditRows.Data r=>option_map (SparseRead.slice off n) (fetch r) end end.
Lemma try_exact c off n : try_piece c off n=SparseRead.piece 0%N (realize c) off n.
Proof. destruct n; [unfold SparseRead.piece;reflexivity|]. destruct c as [r|w]; [|reflexivity].
 cbn [try_piece realize]; destruct (fetch r); reflexivity. Qed.
Fixpoint read_chunks cs off count := match cs with []=>Some [] | c::rest=>match count with 0=>Some [] | S _=>
 let '(n,next,rem):=SparseRead.step off count (width c) in
 match try_piece c off n with None=>None | Some prefix=> option_map (app prefix) (read_chunks rest next rem) end end end.
Lemma scan_refinement cs off count : read_chunks cs off count=SparseRead.scan 0%N (map realize cs) off count.
Proof. revert off count; induction cs as [|c rest IH]; intros off count; cbn [map SparseRead.scan read_chunks]; [reflexivity|].
 destruct count as [|n].
 - change (Some []=SparseRead.scan 0%N (map realize (c::rest)) off 0). rewrite SparseRead.sparse_read_exact; reflexivity.
 - unfold SparseRead.step,SparseRead.step_with; rewrite width_realize,try_exact,IH.
   destruct (SparseRead.piece _ _ _ _), (SparseRead.scan _ _ _ _); reflexivity. Qed.
Theorem range_exact cs off count : read_chunks cs off count=SparseRead.collect (SparseRead.slice off count (flat_map logical_bytes cs)).
Proof. rewrite scan_refinement,SparseRead.sparse_read_exact. f_equal; f_equal. induction cs; cbn [map flat_map]; [reflexivity|now rewrite observe_realize,IHcs]. Qed.
Lemma logical_length cs : length (flat_map logical_bytes cs)=FileLength.logical (map width cs).
Proof. induction cs as [|c cs IH]; [reflexivity|]. cbn [flat_map map FileLength.logical]; rewrite length_app,IH,<-observe_realize,SparseRead.observed_width,width_realize; reflexivity. Qed.
Definition available_with {T} (sub meet:T->T->T) eof off size := meet size (sub eof off).
Definition window eof off size := available_with Nat.sub Nat.min eof off size.
Lemma window_bounds eof off size : window eof off size<=size /\ (window eof off size>0 -> off<eof /\ off+window eof off size<=eof).
Proof. unfold window,available_with; lia. Qed.
Definition clipped cs eof off size := read_chunks cs off (window eof off size).
Theorem recovered_read birth parent b cs off count : stream_map birth parent b=Some cs ->
 clipped cs (FileLength.reported max (map width cs)) off count=SparseRead.collect (SparseRead.slice off count (flat_map logical_bytes cs)).
Proof. intro H; apply recovered_shape in H. unfold clipped,window,available_with; rewrite range_exact,FileLength.reported_exact by exact H.
 now rewrite <-logical_length,SparseRead.clip_slice. Qed.
Corollary recovered_fault birth parent b cs off count : stream_map birth parent b=Some cs ->
 (clipped cs (FileLength.reported max (map width cs)) off count=None <-> In None (SparseRead.slice off count (flat_map logical_bytes cs))).
Proof. intros H; rewrite (recovered_read _ _ _ _ _ _ H); apply SparseRead.collect_fault. Qed.
Corollary direct_read r off count : let cs:=[EditRows.Data r] in clipped cs (width (EditRows.Data r)) off count=
 SparseRead.collect (SparseRead.slice off count (logical_bytes (EditRows.Data r))).
Proof. cbv zeta; unfold clipped,window,available_with; rewrite range_exact; cbn [flat_map]; rewrite app_nil_r.
 pose proof (logical_length [EditRows.Data r]) as L; cbn [flat_map map FileLength.logical] in L; rewrite app_nil_r,Nat.add_0_r in L.
 now rewrite <-L,SparseRead.clip_slice. Qed.
End Reader.
