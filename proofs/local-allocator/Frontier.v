(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat NArith Lia.
Require Abandoned Row Leaf Frame RootCatalog RootHeader RootReferences RootSector.
Import ListNotations.
Definition tag := 2.
Definition word := 8.
Definition width := word+word.
Definition hi size := (size-Frame.label)%N.
Definition extent start len := Row.put word start ++ Row.put word len.
Definition start_of b := Row.get (firstn word b).
Definition len_of b := Row.get (skipn word b).
Definition rows end_ start := if (start=?end_)%N then [] else [extent start (end_-start)%N].
Definition encode end_ start := Leaf.encode tag width (rows end_ start).
Definition admissible size start := start=hi size \/ Frame.slot size start=true.
Inductive test := InSlot | EndsAtBackup.
Definition checks := [InSlot;EndsAtBackup].
Definition pass size start len t := match t with InSlot=>Frame.slot size start | EndsAtBackup=>(start+len=?hi size)%N end.
Definition read_rows size (rs:list (list N)) := match rs with []=>Some (hi size) | [b]=>
 let start:=start_of b in if forallb (pass size start (len_of b)) checks then Some start else None | _=>None end.
Definition decode size b := match Leaf.decode Leaf.format1_payload tag width b with None=>None | Some rs=>read_rows size rs end.
Definition fits size := (hi size < Row.bound word)%N.
Lemma profile : Leaf.profile tag width Leaf.format1_payload.
Proof. unfold Leaf.profile; repeat split;apply Nat.ltb_lt || apply Nat.leb_le;vm_compute;reflexivity. Qed.
Lemma extent_width s l : length (extent s l)=width.
Proof. unfold extent,width;rewrite length_app,!Row.put_length; reflexivity. Qed.
Lemma read_extent s l : (s<Row.bound word)%N -> (l<Row.bound word)%N ->
 start_of (extent s l)=s /\ len_of (extent s l)=l.
Proof. intros S L;unfold start_of,len_of,extent. rewrite <- (Row.put_length word s) at 1 4.
 destruct (Catalog.cut (Row.put word s) (Row.put word l)) as [F K]. rewrite F,K,!Row.get_put by assumption;auto. Qed.
Lemma extent_inverse b : Row.octets b -> length b=width -> extent (start_of b) (len_of b)=b.
Proof. intros B W; unfold start_of,len_of,extent. assert (L:length (firstn word b)=word) by (rewrite length_firstn,W; reflexivity).
 assert (R:length (skipn word b)=word) by (rewrite length_skipn,W;reflexivity).
 assert (Oct:Row.octets (firstn word b) /\ Row.octets (skipn word b)) by (apply Forall_app;now rewrite firstn_skipn).
 destruct Oct as [F S]. pose proof (Row.put_get _ F) as A;pose proof (Row.put_get _ S) as D. rewrite L in A;rewrite R in D. rewrite A,D;apply firstn_skipn. Qed.
Lemma checks_exact z s l : forallb (pass z s l) checks=true <-> Frame.slot z s=true /\ (s+l=hi z)%N.
Proof. cbn [checks forallb pass];rewrite !Bool.andb_true_iff,N.eqb_eq;tauto. Qed.
Lemma slot_before size s : Frame.slot size s=true -> (s<hi size)%N.
Proof. unfold Frame.slot,hi;rewrite !Bool.andb_true_iff,N.ltb_lt;tauto. Qed.
Lemma leaf_roundtrip z s : Leaf.decode Leaf.format1_payload tag width (encode z s)=Some (rows z s).
Proof. apply Leaf.leaf_roundtrip; [apply profile|unfold rows;destruct (_=?_)%N;constructor;auto using extent_width;constructor|].
 unfold rows;destruct (_=?_)%N;apply Nat.leb_le;vm_compute;reflexivity. Qed.
Theorem writer_reader size s : fits size -> admissible size s -> decode size (encode (hi size) s)=Some s.
Proof. intros F A;unfold decode;rewrite leaf_roundtrip;unfold rows.
 destruct (s=?hi size)%N eqn:E; [apply N.eqb_eq in E;now subst|]. apply N.eqb_neq in E; destruct A as [A|A];[contradiction|].
 pose proof (slot_before _ _ A) as B. destruct (read_extent s (hi size-s)%N) as [S L]; [unfold fits in F;lia|unfold fits in F;lia|].
 cbn [read_rows];rewrite S,L. assert (G:forallb (pass size s (hi size-s)) checks=true) by (apply checks_exact;split;auto;lia).
 now rewrite G. Qed.
Theorem frontier_exact size b s : Row.octets b -> fits size ->
 (decode size b=Some s <-> admissible size s /\ b=encode (hi size) s).
Proof. intros Bytes Fit; split; [|intros [A ->];now apply writer_reader].
 unfold decode;destruct (Leaf.decode _ _ _ _) as [rs|] eqn:H;try discriminate.
 apply (Leaf.leaf_exact _ _ _ _ _ profile) in H as [E [U _]].
 destruct rs as [|r [|r' tl]]; [intros [= <-];split;[left;reflexivity|unfold encode,rows;now rewrite N.eqb_refl]| |discriminate].
 cbn [read_rows];destruct (forallb _ _) eqn:G;try discriminate. intros [= <-];apply checks_exact in G as [A Ends];split;[now right|].
 pose proof (slot_before _ _ A) as Bound. unfold encode,rows;rewrite (proj2 (N.eqb_neq (start_of r) (hi size)) ltac:(lia)).
 assert (W:length r=width) by (inversion U;assumption). assert (B:Row.octets r).
 { rewrite E in Bytes; unfold Leaf.encode in Bytes;apply Forall_app in Bytes as [_ B];cbn [concat] in B; now rewrite app_nil_r in B. }
 replace (hi size-start_of r)%N with (len_of r) by lia. now rewrite extent_inverse by assumption. Qed.

(* The allocator itself takes one frame. A full arena is a valid state but
   cannot stage another record. Tests against mathematical naturals below
   justify the checked machine addition in the Rust adapter. *)
Definition stage size at_ := if Frame.slot size at_ then Some (encode (hi size) (at_+Frame.block)%N) else None.
Definition progresses (previous s:N) := (previous<=?s)%N.
Lemma after_slot size at_ : Frame.layout size -> Frame.slot size at_=true -> admissible size (at_+Frame.block)%N.
Proof. intros Layout S;pose proof (proj1 (Frame.slot_exact _ _ Layout) S) as (M&Lo&Hi).
 destruct (N.eq_dec (at_+Frame.block)%N (hi size));[now left|right]. unfold Frame.slot;
 rewrite !Bool.andb_true_iff,N.eqb_eq,N.leb_le,N.ltb_lt. split;[split|unfold hi in n;lia];[|lia].
 replace (at_+Frame.block)%N with (at_+1*Frame.block)%N by lia. now rewrite N.Div0.mod_add. Qed.
Theorem stage_exact size at_ b : Frame.layout size -> fits size -> (stage size at_=Some b <->
 Frame.slot size at_=true /\ b=encode (hi size) (at_+Frame.block)%N /\ decode size b=Some (at_+Frame.block)%N).
Proof. intros L F;unfold stage;destruct (Frame.slot size at_) eqn:S.
 - split;[intros [= <-];split;auto;split;auto;apply writer_reader;auto using after_slot|intros [_ [-> _]];reflexivity].
 - split;[discriminate|intros [Bad _];discriminate]. Qed.
Theorem last_slot_full size at_ b : Frame.layout size -> fits size -> (at_+Frame.block=hi size)%N ->
 stage size at_=Some b -> b=Leaf.encode tag width [] /\ decode size b=Some (hi size).
Proof. intros L F E H;apply (stage_exact _ _ _ L F) in H as [_ [W D]]. rewrite E in W,D. unfold encode,rows in W;rewrite N.eqb_refl in W;auto. Qed.
Corollary no_slot_after_full size : stage size (hi size)=None.
Proof. unfold stage;destruct (Frame.slot size (hi size)) eqn:S;auto.
 exfalso;pose proof (slot_before _ _ S);lia. Qed.
Definition read_root hash raw c size rs := let row:=RootCatalog.get rs RootCatalog.Alloc in
 match Frame.read_frame hash raw (RootCatalog.who c) size (RootCatalog.who c) 1 (RootReferences.addr row) (RootCatalog.bind c rs RootCatalog.Alloc) with
 | Some b=>decode size b | None=>None end.
Theorem root_allocator seal hash raw c size parity sector h rs stamp s :
 RootHeader.sized c -> length sector=4096 -> Frame.layout size -> fits size ->
 (forall off bs, raw off=Some bs -> Row.octets bs) -> RootSector.classify seal c (hi size) parity sector=RootSector.Valid h rs stamp ->
 read_root hash raw c size rs=Some s -> let row:=RootReferences.allocator rs in
 admissible size s /\ exists im, raw (RootReferences.addr row)=Some im /\
 im=Frame.image (RootCatalog.key c RootCatalog.Alloc (RootReferences.revision row)) (encode (hi size) s) /\
 hash im=RootCatalog.nums (RootReferences.digest row).
Proof. intros C W L F Bytes V. apply (RootSector.sector_exact _ _ _ _ _ _ _ _ C W) in V as [[_ [T _]] _]. unfold read_root.
 destruct (Frame.read_frame _ _ _ _ _ _ _ _) as [b|] eqn:R;try discriminate. intro D.
 apply (Frame.member_read_exact _ _ _ _ _ _ _ _ _ L (RootCatalog.binding_typed _ _ _ C T)) in R.
 destruct R as (_&_&_&_&_&im&Read&Len&_&Img&Digest).
 pose proof (Bytes _ _ Read) as O;rewrite Img in O;unfold Frame.image in O. apply Forall_app in O as [_ O];apply Forall_app in O as [B _].
 apply (frontier_exact _ _ _ B F) in D as [A ->]. split;auto. exists im;repeat split;assumption. Qed.
Theorem retained_monotone size b old s : Row.octets b -> fits size -> decode size b=Some s -> progresses old s=true ->
 (old<=s<=hi size)%N /\ (forall off, (off<old)%N -> (off<s)%N).
Proof. intros B F D G;apply (frontier_exact _ _ _ B F) in D as [A _]. unfold progresses in G;apply N.leb_le in G.
 assert (H:(s<=hi size)%N) by (destruct A as [->|S];[reflexivity|apply N.lt_le_incl;now apply slot_before]).
 split;[auto|intros;lia]. Qed.

(* The recovered suffix is committed space accounting, not permission to
   reuse abandoned bytes. Instantiate the independent sparse-scan proof at
   the frontier decoded from the allocator record. *)
Definition recovery_end size b es := option_map (fun s=>Abandoned.align_end 4095
 (Abandoned.scan es (N.to_nat s) (N.to_nat s))) (decode size b).
Theorem abandoned_limit size b s es k : decode size b=Some s ->
 (exists frontier, recovery_end size b es=Some frontier /\ frontier<=k*4096) <->
 N.to_nat s <= k*4096 /\ forall i, nth_error (Abandoned.image es) i=Some true -> N.to_nat s+i<k*4096.
Proof. intro H;unfold recovery_end;rewrite H;cbn [option_map];rewrite <-(Abandoned.recovered_allocation_limit es (N.to_nat s) 4095 k).
 split;[intros (v&[= <-]&A);exact A|intro A;eexists;split;[reflexivity|exact A]]. Qed.
