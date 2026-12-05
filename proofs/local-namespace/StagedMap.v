(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Bool.Bool Lia.
Require Import EditRows EditLayout EditBytes EditReuse FileMapWire.
Require RecoveredRead Row Catalog Leaf FileLength SparseRow FileKey.
Import ListNotations.

(* Persistent evidence about a data frame. Whether it belongs at an interior
   or a tail width is an edit-layout decision, not a property of the frame. *)
Definition data_ref birth parent i r := Row.fits r /\ Row.ordinal r=N.of_nat i /\
 Catalog.valid parent (N.of_nat max) 1 r /\ birth<=N.to_nat (Row.revision r).
Lemma ref_later b p q i r : (p<=q)%N -> data_ref b p i r -> data_ref b q i r.
Proof. unfold data_ref,Catalog.valid. intros; intuition lia. Qed.
Lemma prior_row birth parent start cs j r : good birth parent start cs -> nth_error cs j=Some (Data r) ->
 data_ref birth parent (start+j) r.
Proof. revert start j; induction cs as [|c cs IH]; intros start [|j] G; try discriminate.
 - cbn [nth_error]; intros [= ->]. destruct G as [[F [O [V [B _]]]] _]. rewrite Nat.add_0_r; unfold data_ref; tauto.
 - cbn [nth_error]; intros H; replace (start+S j) with (S start+j) by lia; eapply IH; [exact (proj2 G)|exact H]. Qed.

Definition width := RecoveredRead.width.
Definition sound birth parent i (c:desc) := match c with Data r=>data_ref birth parent i r | Hole _=>True end.
Definition is_hole (c:desc) := match c with Data _=>false | Hole _=>true end.
Definition sparse s := match s with Sparse=>true|_=>false end.
Definition capacity := Leaf.limit max stride.
Lemma profile_size : 0<max /\ 0<capacity /\ (N.of_nat max < FileKey.capacity 4)%N.
Proof. split; [apply Nat.ltb_lt; reflexivity|split; [apply Nat.ltb_lt; reflexivity|reflexivity]]. Qed.
Lemma admits_slots birth parent start cs : Forall2 (sound birth parent) (seq start (length cs)) cs ->
 FileLength.accepted_rows max (map width cs)=true -> good birth parent start cs.
Proof. revert start; induction cs as [|c cs IH]; intros i S W; [exact I|].
 cbn [seq length] in S; inversion S as [|? ? ? ? H Tail]; subst.
 cbn [map FileLength.accepted_rows] in W; apply andb_true_iff in W as [Head Rest]. split; [|eapply IH; eassumption].
 destruct cs as [|x xs], c as [r|w]; cbn [FileLength.interior map] in Head;
 unfold admitted_slot,span; cbn [negb]; cbn [width RecoveredRead.width] in Head.
 all: try solve [rewrite N2Nat.id in Head; unfold sound,data_ref in H; tauto].
 all: split; [apply SparseRow.span_exact in Head; pose proof profile_size; lia|exact Head]. Qed.

Section Edit.
Variables (birth:nat) (old_parent parent:N) (len old_count start span:nat) (op:operation) (input:list N).
Variable prior:nat->option Row.row.
Variable old_bytes:nat->list N.
Hypothesis old_valid : forall i r, prior i=Some r -> data_ref birth old_parent i r.
Hypothesis forward : (old_parent<=parent)%N.
Hypothesis supplied : op=Write -> length input=span.
Definition previous i := match prior i with Some r=>r | None=>Row.R 0 0 0 0 0 0 [] end.
Definition planned := width_at max len.
Definition path i := let '(lo,hi):=overlap (i*max) (planned i) start span in
 choice (option_map (fun r=>N.to_nat (Row.payload_len r)) (prior i)) (planned i) (lo<?hi) op (hi-lo=?planned i).
Definition rebuilt i := apply_edit 0%N op input (old_bytes i) (i*max) (planned i) start span.
Variable persist : nat -> list N -> option Row.row.
(* Contract of a successful typed append, not of the completed map. *)
Hypothesis append : forall i bytes r, persist i bytes=Some r -> data_ref birth parent i r /\ Row.payload_len r=N.of_nat (length bytes) /\ Row.revision r=parent.
Definition slots := chunks_for len max.
Definition stage := assemble persist 0 (prepared path previous planned rebuilt old_count slots).
Definition indirect := is_map max len (sparse (path 0)).
Lemma kept i : path i=Retain -> exists r, prior i=Some r /\ N.to_nat (Row.payload_len r)=planned i.
Proof. unfold path; destruct (overlap _ _ _ _); intro R; apply retain_exact in R as [_ W].
 destruct (prior i) as [r|]; cbn in W; try discriminate; exists r; split; congruence. Qed.
Lemma row_facts i c : EditRows.expected path previous planned rebuilt persist i=Some c ->
 sound birth parent i c /\ width c=planned i /\ is_hole c=sparse (path i).
Proof. unfold EditRows.expected. destruct (path i) eqn:S; cbn [choose].
 - intros [= <-]. destruct (kept _ S) as [r [P W]]. unfold previous; rewrite P.
   split; [apply (ref_later _ _ _ _ _ forward), old_valid,P|auto].
 - intros [= <-]; repeat split.
 - destruct (persist i (rebuilt i)) as [r|] eqn:A; try discriminate. intros [= <-].
   destruct (append _ _ _ A) as [F [L _]]. split; [exact F|]. split; [|reflexivity].
   unfold width,RecoveredRead.width; rewrite L,Nat2N.id; exact (proj1 (bytes_exact _ _ _ _ _ _ _ _ supplied)). Qed.
Lemma stages_facts cs : stage=Some cs -> Forall2 (sound birth parent) (seq 0 slots) cs /\ map width cs=widths max len /\
 (forall c, nth_error cs 0=Some c -> is_hole c=sparse (path 0)).
Proof. unfold stage; rewrite indexed_rows; intro A. split.
 - induction A; constructor; auto; now apply row_facts in H as [S _].
 - split.
   + change (map width cs=map planned (seq 0 slots)). induction A; cbn [map]; auto; apply row_facts in H as [_ [-> _]]; now f_equal.
   + intros c E. pose proof (row_position _ _ _ _ _ 0 slots cs 0 c A E) as R; apply row_facts in R; tauto. Qed.
Theorem staged_map_recovers cs : len<=capacity*max -> indirect=true -> stage=Some cs ->
 decode_map birth parent (encode_map cs)=Some cs /\ FileLength.reported max (map width cs)=len /\ good birth parent 0 cs.
Proof. intros Cap Ind A; destruct (stages_facts _ A) as [S [W K]].
 pose proof profile_size as [P [C _]]. pose proof (staged_layout_recovers max capacity len (sparse (path 0)) P C Cap) as H.
 fold indirect in H; rewrite Ind in H; cbn [recoverable recovered_length] in H.
 destruct H as [[[Non Acc] [Limit Many]] End]. rewrite <-W in *.
 assert (L:length cs=slots) by (apply (f_equal (@length nat)) in W; unfold widths in W; rewrite !length_map,length_seq in W; exact W).
 assert (G:good birth parent 0 cs) by (rewrite <-L in S; exact (admits_slots birth parent 0 cs S Acc)). split; [|auto].
 apply file_map_roundtrip; [exact G|now rewrite length_map in Limit|].
 destruct cs as [|c [|d rest]]; [contradiction| |destruct c;reflexivity]. destruct c as [r|w]; [|reflexivity].
 destruct Many as [M|M]; [cbn in M;lia|]. specialize (K (Data r) eq_refl); rewrite M in K; discriminate. Qed.
Lemma empty_not_sparse : len=0 -> sparse (path 0)=false.
Proof. intro Z; unfold path,planned; rewrite Z; unfold overlap,overlap_with,width_at,width_with.
 cbn [Nat.mul Nat.add Nat.sub Nat.min]; rewrite Nat.min_0_r, (proj2 (Nat.ltb_ge _ 0) (Nat.le_0_l _)).
 destruct (prior 0) as [r|]; cbn [option_map choice route route_with]; [destruct (N.to_nat (Row.payload_len r)=?0)|]; reflexivity. Qed.
Theorem staged_direct_recovers cs : len<=capacity*max -> indirect=false -> stage=Some cs ->
 exists r, cs=[Data r] /\ data_ref birth parent 0 r /\ N.to_nat (Row.payload_len r)=len.
Proof. intros Cap Ind A; destruct (stages_facts _ A) as [S [W K]]. pose proof profile_size as [P [C _]].
 pose proof (staged_layout_recovers max capacity len (sparse (path 0)) P C Cap) as H.
 fold indirect in H; rewrite Ind in H; cbn [recoverable recovered_length] in H.
 destruct H as [[w [Shape [Bound Kind]]] End]. rewrite Shape in End,W; cbn in End; subst w.
 destruct cs as [|c [|d rest]]; try discriminate W. inversion S; subst. destruct c as [r|w].
 - exists r; split; [reflexivity|]. split; [assumption|injection W; auto].
 - specialize (K (Hole w) eq_refl); destruct Kind as [Z|Not]; [rewrite (empty_not_sparse Z) in K|rewrite Not in K]; discriminate. Qed.
End Edit.

(* Discharge the append evidence with the actual frame writer. The medium
   chooses the address and can refuse to append; neither case can alter a
   successful receipt's submitted key, width, or digest. *)
Definition fresh hash dataset inode parent (i:nat) bytes (offset:option N) :=
 let k:=Frame.K Frame.Data (FileKey.file_object inode) parent (N.of_nat i) dataset in
 match offset,Frame.writer hash k bytes with Some off,Some (ref,_)=>Some
 (Row.R (Frame.ordinal (Frame.identity ref)) off 1 (Frame.version (Frame.identity ref))
 (N.of_nat (Frame.declared ref)) (Frame.code (Frame.ty (Frame.identity ref))) (Frame.digest ref)) | _,_=>None end.
Theorem fresh_contract hash dataset inode birth parent i bytes off r :
 (forall image, length (hash image)=32) -> (forall a,off=Some a -> (a<Row.bound 8)%N) ->
 (0<parent<Row.bound 8)%N -> birth<=N.to_nat parent -> (N.of_nat i<Row.bound 8)%N ->
 fresh hash dataset inode parent i bytes off=Some r ->
 data_ref birth parent i r /\ Row.payload_len r=N.of_nat (length bytes) /\ Row.revision r=parent.
Proof. intros Digest Address Gen Born Ord. unfold fresh,Frame.writer; destruct off as [a|]; try discriminate.
 destruct (length bytes<=?Frame.maximum) eqn:B; try discriminate. intros [= <-]. apply Nat.leb_le in B.
 specialize (Address a eq_refl). change (length bytes<=max) in B.
 assert (Small:(N.of_nat (length bytes)<Row.bound 4)%N) by (pose proof profile_size; change (Row.bound 4) with (FileKey.capacity 4); lia).
 unfold data_ref,Catalog.valid,Row.fits; cbn [Frame.identity Frame.declared Frame.digest Frame.version Frame.ordinal Frame.ty Frame.code Row.digest Row.revision Row.payload_len Row.kind Row.ordinal Row.allocation].
 split; [split; [split; [intro f; destruct f; cbn [Row.scalar Row.width Row.ordinal Row.offset Row.revision Row.allocation Row.payload_len Row.kind]; assumption || reflexivity || lia|apply Digest]|intuition lia]|auto]. Qed.

(* A remounted file is not assumed to be output from this writer. Recover
   the old-data premise from the accepted leaf and the u8 input type. *)
Lemma octet_word bs : Row.octets bs -> (Row.get bs<Row.bound (length bs))%N.
Proof. induction 1; cbn [length Row.get Row.bound]; lia. Qed.
Lemma parsed_word b f : Row.octets b -> length b=stride -> In f Row.ref_fields ->
 (Row.get (Row.slice Row.ref_fields b f)<Row.bound (Row.width f))%N.
Proof. intros O W F. unfold Row.slice; fold (FileMapCanonical.window b (Row.position Row.ref_fields f) (Row.width f)).
 pose proof (octet_word _ (FileMapCanonical.cut_octets b (Row.position Row.ref_fields f) (Row.width f) O)) as B.
 rewrite FileMapCanonical.window_size in B; [exact B|destruct f; cbn in F; change (length b=64) in W; cbn; intuition lia || congruence]. Qed.
Lemma parsed_fits b i : Row.octets b -> length b=stride -> (N.of_nat i<Row.bound 8)%N -> Row.fits (position (Catalog.ref_parse b) (N.of_nat i)).
Proof. intros O W I; split.
 - intro f; destruct f; first [exact I|reflexivity|apply (parsed_word b _ O W); simpl;tauto].
 - change (length (FileMapCanonical.window b 32 32)=32); apply FileMapCanonical.window_size; change (length b=64) in W; lia. Qed.
Lemma reimport_slot birth p i last b r : Row.octets b -> length b=stride -> (N.of_nat i<Row.bound 8)%N ->
 decode_slot birth p i last b=Some (Data r) -> data_ref birth p i r.
Proof. intros O W I; unfold decode_slot; cbv zeta; destruct (SparseRow.classify _); try discriminate.
 - destruct (SparseRow.decode_hole _ _ _); discriminate.
 - destruct (Catalog.ref_decode _ _ _ _) as [src|] eqn:R; try discriminate.
   destruct (FileRevision.check _ _ _) eqn:B; try discriminate. destruct (FileMapWire.span _ _ _); try discriminate.
   intros [= <-]. apply Catalog.ref_decode_exact in R as [_ [<- V]]. apply FileRevision.window_exact in B.
   split; [apply parsed_fits; assumption|]. split; [reflexivity|]. split; [exact V|exact (proj1 B)]. Qed.
Lemma imported_rows birth p i rs cs : Forall Row.octets rs -> Leaf.uniform stride rs -> i+length rs<=capacity ->
 read_slots birth p i rs=Some cs -> forall j r,nth_error cs j=Some (Data r) -> data_ref birth p (i+j) r.
Proof. revert i cs; induction rs as [|b rs IH]; intros i cs Oct U Cap; cbn [read_slots].
 - intros [= <-] [] r; discriminate.
 - inversion Oct; inversion U; subst. destruct (decode_slot _ _ _ _ _) as [c|] eqn:D; try discriminate.
   destruct (read_slots _ _ _ _) as [xs|] eqn:E; try discriminate. intros [= <-] [|j] r At.
   + cbn in At; injection At as Eq; subst c; rewrite Nat.add_0_r; eapply reimport_slot; try eassumption.
     change (N.of_nat i < 18446744073709551616)%N. change (i+S (length rs)<=62) in Cap; lia.
   + cbn in At; replace (i+S j) with (S i+j) by lia; eapply IH; try eassumption; cbn [length] in Cap; lia. Qed.
Theorem imported_prior birth p b cs j r : Row.octets b -> FileMapCanonical.stream_map birth p b=Some cs ->
 nth_error cs j=Some (Data r) -> data_ref birth p j r.
Proof. rewrite FileMapCanonical.stream_exact; intros O A At. apply accepted_leaf_exact in A as [rs [-> [U [Cap [R _]]]]].
 unfold Leaf.encode in O; apply Forall_app in O as [_ O]; apply Forall_concat in O.
 exact (imported_rows _ _ 0 _ _ O U Cap R _ _ At). Qed.

Definition old_data (cs:list desc) i := match nth_error cs i with Some (Data r)=>Some r | _=>None end.
Definition issue hash dataset inode parent (alloc:nat->list N->option N) i payload :=
 if (N.of_nat i <? Row.bound 8)%N then fresh hash dataset inode parent i payload (alloc i payload) else None.
Lemma live_ordinal len i : len<=capacity*max -> i<chunks_for len max -> (N.of_nat i<Row.bound 8)%N.
Proof. intros Cap Live. destruct profile_size as [P [C _]]. destruct (planner_bounds max len capacity i P C Cap Live) as [L _].
 change (chunks_for len max<=62) in L; change (N.of_nat i<18446744073709551616)%N; lia. Qed.
Theorem reedit_recovers hash dataset inode birth old_parent parent old_wire old_cs alloc len start span op input old_bytes cs :
 Row.octets old_wire -> FileMapCanonical.stream_map birth old_parent old_wire=Some old_cs ->
 (old_parent<=parent)%N -> (0<parent<Row.bound 8)%N -> birth<=N.to_nat parent ->
 (forall image, length (hash image)=32) -> (forall i bs a, alloc i bs=Some a -> (a<Row.bound 8)%N) ->
 (op=Write -> length input=span) -> len<=capacity*max ->
 let prior:=old_data old_cs in let ind:=indirect len start span op prior in
 stage len (length old_cs) start span op input prior old_bytes (issue hash dataset inode parent alloc)=Some cs ->
 if ind then FileMapCanonical.stream_map birth parent (encode_map cs)=Some cs /\ FileLength.reported max (map width cs)=len
 else exists r, cs=[Data r] /\ data_ref birth parent 0 r /\ N.to_nat (Row.payload_len r)=len.
Proof. intros O Old Later Gen Born Hash Addr Input Cap; cbv zeta; intro A.
 assert (Keep:forall i r,old_data old_cs i=Some r -> data_ref birth old_parent i r).
 { intros i r; unfold old_data. destruct (nth_error old_cs i) as [[p|w]|] eqn:N; try discriminate.
   intros [= <-]; eapply imported_prior; eassumption. }
 assert (App:forall i bs r,issue hash dataset inode parent alloc i bs=Some r -> data_ref birth parent i r /\ Row.payload_len r=N.of_nat (length bs) /\ Row.revision r=parent).
 { intros i bs r. unfold issue; destruct (N.of_nat i <? Row.bound 8)%N eqn:I; try discriminate. apply N.ltb_lt in I; apply fresh_contract; auto; apply Addr. }
 destruct (indirect _ _ _ _ _) eqn:I.
 - rewrite FileMapCanonical.stream_exact. destruct (staged_map_recovers _ _ _ _ _ _ _ _ _ _ _ Keep Later Input _ App _ Cap I A) as [R [E _]]; auto.
 - eapply staged_direct_recovers; eassumption. Qed.

(* Encode the final descriptor vector, not a second independently indexed
   stream. The cached vector and serialized rows are the very same sequence. *)
Definition freeze cs := (cs, map wire cs).
Lemma freeze_matches cs : freeze cs=collect wire cs [] [].
Proof. unfold freeze; symmetry; apply cache_matches_wire. Qed.
Lemma freeze_leaf cs : Leaf.encode file_tag stride (snd (freeze cs))=encode_map cs.
Proof. reflexivity. Qed.
