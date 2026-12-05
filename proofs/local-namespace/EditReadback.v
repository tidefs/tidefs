(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Bool.Bool Lia.
Require Import StagedMap.
Require EditRows EditBytes EditReuse EditLayout FileMapWire RecoveredRead SparseRead Frame Row.
Import ListNotations.

(* Addresses in all planned chunks concatenate into exactly [0,len).
   This is independent of data placement and includes the empty direct file. *)
Definition addresses page len i := seq (i*page) (EditLayout.width_at page len i).
Lemma address_run page len i n : flat_map (addresses page len) (seq i n)=
 seq (i*page) (Nat.min (len-i*page) (n*page)).
Proof. revert i; induction n as [|n IH]; intro i; cbn [seq flat_map]; [rewrite Nat.mul_0_l,Nat.min_0_r;reflexivity|].
 rewrite IH; unfold addresses,EditLayout.width_at,EditLayout.width_with. rewrite !Nat.mul_succ_l.
 destruct (Nat.le_ge_cases (len-i*page) page) as [Short|Full].
 - rewrite Nat.min_l by lia. replace (len-(i*page+page)) with 0 by lia; rewrite Nat.min_0_l; cbn [seq]; rewrite app_nil_r,Nat.min_l by lia; reflexivity.
 - rewrite Nat.min_r by lia. rewrite <-seq_app. f_equal; lia. Qed.
Lemma address_cover len : flat_map (addresses FileMapWire.max len) (seq 0 (slots len))=seq 0 len.
Proof. rewrite address_run; rewrite Nat.mul_0_l,Nat.sub_0_r. f_equal; apply Nat.min_l.
 destruct profile_size as [P _]. pose proof (EditLayout.count_boundary FileMapWire.max len P) as H.
 unfold slots,EditLayout.chunks_for,EditLayout.count_with; cbv zeta in H; destruct H as [[-> Z]|H]; lia. Qed.

(* None on the outside is a failed frame read. Only an absent placement
   supplies an implicit zero-length input to the edit buffer. *)
Definition load_with {R T} (missing:T) (present:R->T) (p:option R) := match p with None=>missing|Some r=>present r end.
Definition load (read:Row.row->option (list N)) p := load_with (Some []) read p.
Lemma failed_load read r : read r=None -> load read (Some r)=None.
Proof. auto. Qed.
Section Edit.
Variables (hash:Frame.hash_fn) (before after:Frame.disk) (m:Frame.member) (sz:N) (dataset:list N) (inode:N).
Variables (len old_count start span:nat) (op:EditBytes.operation) (input:list N) (prior:nat->option Row.row) (old:nat->list N).
Variable persist : nat -> list N -> option Row.row.
Let page := FileMapWire.max.
Let prior_read := RecoveredRead.fetch hash before m sz dataset inode.
Let next_read := RecoveredRead.fetch hash after m sz dataset inode.
Let observed := RecoveredRead.logical_bytes hash after m sz dataset inode.
Hypothesis lengths : op=EditBytes.Write -> length input=span.
Hypothesis source : forall i, load prior_read (prior i)=Some (old i).
(* Only retained placements need to stay unchanged; rebuilt frames can live
   elsewhere. The next-read contract for fresh frames is discharged below. *)
Hypothesis same_old : forall i r, path len start span op prior i=EditReuse.Retain -> prior i=Some r -> after (Row.offset r)=before (Row.offset r).
Hypothesis appended : forall i bs r, persist i bs=Some r -> next_read r=Some bs.
Definition old_option i := option_map (fun _=>old i) (prior i).
Lemma old_payload i : EditReuse.payload (old_option i)=old i.
Proof. specialize (source i) as H; unfold old_option; destruct (prior i); [reflexivity|now injection H]. Qed.
Lemma old_width i : option_map (@length N) (old_option i)=option_map (fun r=>N.to_nat (Row.payload_len r)) (prior i).
Proof. specialize (source i) as H; unfold old_option; destruct (prior i); [|reflexivity]. cbn [option_map]; f_equal. exact (RecoveredRead.fetch_width _ _ _ _ _ _ _ _ H). Qed.
Lemma same_path i : EditReuse.plan_chunk (old_option i) (i*page) (planned len i) start span op=path len start span op prior i.
Proof. unfold EditReuse.plan_chunk,path; rewrite old_width; reflexivity. Qed.
Definition content i := EditReuse.stage_content 0%N (old_option i) (i*page) (planned len i) start span op input.
Definition byte_at q := if (start<=?q) && (q<?start+span) then EditBytes.input_byte 0%N op input (q-start)
 else nth (q mod page) (old (q/page)) 0%N.
Definition intended := map byte_at (seq 0 len).
Lemma slot_content i : content i=map byte_at (addresses page len i).
Proof. pose proof (EditReuse.stage_exact 0%N (old_option i) (i*page) (planned len i) start span op input lengths) as [L At].
 fold (content i) in L,At; unfold addresses. apply (nth_ext _ _ 0%N (byte_at 0)); [now rewrite length_map,length_seq|].
 intros j J; rewrite L in J; rewrite (At _ J), map_nth, seq_nth by exact J. rewrite old_payload.
 unfold byte_at,EditBytes.expected. assert (P:0<page) by apply profile_size.
 assert (B:j<page) by (unfold planned,EditLayout.width_at,EditLayout.width_with in J; unfold page; lia).
 assert (M:(i*page+j) mod page=j) by (rewrite Nat.add_comm,Nat.Div0.mod_add; now apply Nat.mod_small).
 rewrite M,Nat.div_add_l,Nat.div_small,Nat.add_0_r by lia; reflexivity. Qed.
Lemma retained_read i r : path len start span op prior i=EditReuse.Retain -> prior i=Some r -> next_read r=Some (old i).
Proof. intros R P. specialize (source i) as S; rewrite P in S. change (prior_read r=Some (old i)) in S.
 unfold next_read,prior_read,RecoveredRead.fetch,Frame.read_frame in *; now rewrite (same_old i r R P). Qed.
Lemma materialized_bytes i c : EditRows.expected (path len start span op prior) (previous prior) (planned len)
 (rebuilt len start span op input old) persist i=Some c -> observed c=map (@Some N) (content i).
Proof. unfold EditRows.expected,content,EditReuse.stage_content; rewrite same_path; destruct (path _ _ _ _ _ _) eqn:R; cbn [EditRows.choose].
 - intros [= <-]. destruct (kept _ _ _ _ _ _ R) as [r [P _]]. unfold previous; rewrite P,old_payload.
   unfold observed,RecoveredRead.logical_bytes; fold next_read; now rewrite (retained_read _ _ R P).
 - intros [= <-]; rewrite map_repeat; reflexivity.
 - destruct (persist _ _) as [r|] eqn:W; try discriminate. intros [= <-]. rewrite old_payload.
   unfold observed,RecoveredRead.logical_bytes. fold next_read; now rewrite (appended _ _ _ W). Qed.
Theorem whole_edit cs : stage len old_count start span op input prior old persist=Some cs ->
 flat_map observed cs=map (@Some N) intended.
Proof. unfold stage; rewrite EditRows.indexed_rows; intro Rows. unfold intended.
 rewrite <-address_cover. remember (seq 0 (slots len)) as ids. clear Heqids.
 induction Rows; [reflexivity|]. cbn [flat_map map]; rewrite !map_app,IHRows. apply materialized_bytes in H; now rewrite H,slot_content. Qed.
Theorem read_edited_range cs off count : stage len old_count start span op input prior old persist=Some cs ->
 RecoveredRead.clipped hash after m sz dataset inode cs len off count=Some (SparseRead.slice off count intended).
Proof. intro A; unfold RecoveredRead.clipped,RecoveredRead.window,RecoveredRead.available_with.
 rewrite RecoveredRead.range_exact; fold observed; rewrite (whole_edit _ A). unfold SparseRead.slice; rewrite skipn_map,firstn_map,SparseRead.collect_map.
 f_equal; change (SparseRead.slice off (Nat.min count (len-off)) intended=SparseRead.slice off count intended).
 assert (L:length intended=len) by (unfold intended; rewrite length_map,length_seq; reflexivity).
 rewrite <-L; apply SparseRead.clip_slice. Qed.
(* The decoded cache is not assumed to be the staged cache: reconstruct it
   from the actual leaf. Then give the reader its reported EOF, not len. *)
Corollary indirect_readback birth old_parent parent cs off count :
 (forall i r,prior i=Some r -> data_ref birth old_parent i r) -> (old_parent<=parent)%N ->
 (forall i bs r,persist i bs=Some r -> data_ref birth parent i r /\ Row.payload_len r=N.of_nat (length bs) /\ Row.revision r=parent) ->
 len<=capacity*page -> indirect len start span op prior=true -> stage len old_count start span op input prior old persist=Some cs ->
 match FileMapCanonical.stream_map birth parent (FileMapWire.encode_map cs) with None=>None | Some decoded=>
 RecoveredRead.clipped hash after m sz dataset inode decoded (FileLength.reported page (map width decoded)) off count end=
 Some (SparseRead.slice off count intended).
Proof. intros Prior Later App Cap Ind A; destruct (staged_map_recovers _ _ _ _ _ _ _ _ _ _ _ Prior Later lengths _ App _ Cap Ind A) as [R [E _]].
 unfold page; rewrite FileMapCanonical.stream_exact,R,E; apply read_edited_range,A. Qed.
Corollary direct_readback birth old_parent parent cs off count :
 (forall i r,prior i=Some r -> data_ref birth old_parent i r) -> (old_parent<=parent)%N ->
 (forall i bs r,persist i bs=Some r -> data_ref birth parent i r /\ Row.payload_len r=N.of_nat (length bs) /\ Row.revision r=parent) ->
 len<=capacity*page -> indirect len start span op prior=false -> stage len old_count start span op input prior old persist=Some cs ->
 exists r, cs=[EditRows.Data r] /\ RecoveredRead.clipped hash after m sz dataset inode [EditRows.Data r] (N.to_nat (Row.payload_len r)) off count=
 Some (SparseRead.slice off count intended).
Proof. intros Prior Later App Cap Ind A. destruct (staged_direct_recovers _ _ _ _ _ _ _ _ _ _ _ Prior Later lengths _ App _ Cap Ind A) as [r [C [_ L]]].
 exists r; split; [exact C|rewrite <-C,L; apply read_edited_range,A]. Qed.
End Edit.

(* Receipt-to-payload boundary: if the append's exact image occupies its
   admitted slot, the real member verifier returns the input bytes. No
   assumption of injectivity for the hash or equality of fetched bytes. *)
Theorem appended_image_read hash disk m sz dataset inode parent i bs a r :
 let k:=Frame.K Frame.Data (FileKey.file_object inode) parent (N.of_nat i) dataset in
 Frame.typed k -> Frame.layout sz -> Frame.slot sz a=true -> disk a=Some (Frame.image k bs) ->
 fresh hash dataset inode parent i bs (Some a)=Some r -> RecoveredRead.fetch hash disk m sz dataset inode r=Some bs.
Proof. intro k; intros T Layout Slot D. unfold fresh,Frame.writer. fold k.
 destruct (length bs<=?Frame.maximum) eqn:B; try discriminate. intros [= <-]. apply Nat.leb_le in B.
 unfold RecoveredRead.fetch; cbn [Frame.identity Frame.declared Frame.digest Frame.ordinal Frame.version Frame.ty Frame.code Row.allocation Row.offset Row.revision Row.ordinal Row.payload_len Row.digest].
 unfold RecoveredRead.file_ref; cbn [Frame.version Frame.identity Frame.ordinal Frame.declared Frame.digest Row.revision Row.ordinal Row.payload_len Row.digest]; rewrite Nat2N.id.
 apply (proj2 (Frame.member_read_exact hash disk m sz m 1 a (Frame.Ref k (length bs) (hash (Frame.image k bs))) bs Layout T)); apply (Frame.slot_exact _ _ Layout) in Slot.
 split; [reflexivity|split; [reflexivity|]]. destruct Slot as [M [Lo Hi]]. split; [exact M|split; [exact Lo|split; [exact Hi|]]].
 exists (Frame.image k bs); repeat split; assumption || reflexivity. Qed.

Definition allocated (prior:nat->option Row.row) i := match prior i with Some _=>true | None=>false end.
Definition verified read (prior:nat->option Row.row) i := match load read (prior i) with Some _=>true | None=>false end.
Theorem bad_source_no_append read prior next ids i r : In i ids -> prior i=Some r -> next i<>Some EditReuse.Retain -> read r=None ->
 let events:=EditPreflight.run (allocated prior) (verified read prior) next ids in
 (forall j, ~ In (EditPreflight.Persist j) events) /\ ~ In EditPreflight.Publish events.
Proof. intros I P Change E; cbv zeta; apply EditPreflight.failed_preflight_no_write.
 destruct (forallb _ _) eqn:G; [|reflexivity]. apply (proj1 (forallb_forall _ _)) with (x:=i) in G; auto.
 unfold EditPreflight.safe,EditPreflight.required,allocated,verified in G. rewrite P,(failed_load _ _ E) in G.
 destruct (next i) as [[]|]; cbn in G; congruence. Qed.
