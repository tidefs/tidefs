(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat Lia.
Require Import ImportScan.
(* The two seek calls are separate observations on the same held file. An
   unsupported query means read more bytes; a failed seek is never a hole. *)
Inductive reply := Position (off:nat) | Unsupported | Failure.
Inductive data_step := Reject | Finish | Dense | FindHole (off:nat).
Definition classify cur end_ r := match r with Failure=>Reject |Unsupported=>Dense|Position d=>
 if d <? cur then Reject else if end_ <=? d then Finish else FindHole d end.
Definition stop data end_ r := match r with Failure=>None|Unsupported=>Some end_|Position h=>
 if data <? h then Some (Nat.min h end_) else None end.
Definition seek (data hole:nat->reply) cur end_ := match classify cur end_ (data cur) with
 Reject=>None|Dense=>Some (cur,end_)|Finish=>Some (end_,end_)|FindHole d=>option_map (fun h=>(d,h)) (stop d end_ (hole d)) end.
Definition honest disk data := forall cur d n,data cur=Position d -> n<=d-cur -> region disk cur n=repeat false n.
Theorem seek_legal data hole cur end_ d h : cur<end_ -> seek data hole cur end_=Some(d,h) -> legal cur end_ d h=true.
Proof. intros L;unfold seek,classify;destruct (data cur) as [x| |];try discriminate;try (intros [= <- <-];apply legal_exact;lia).
 destruct (Nat.ltb_spec x cur);try discriminate;destruct (Nat.leb_spec end_ x);try (intros [= <- <-];apply legal_exact;lia).
 unfold stop;destruct (hole x) as [y| |];cbn [option_map];try discriminate;try (intros [= <- <-];apply legal_exact;lia);destruct (Nat.ltb_spec x y);cbn [option_map];try discriminate;intros [= <- <-];apply legal_exact;lia. Qed.
Theorem seek_holes disk data hole : honest disk data -> faithful_holes disk (seek data hole).
Proof. intros H cur end_ d h;unfold seek,classify;destruct (data cur) as [x| |] eqn:D;try discriminate;try (intros [= <- <-];rewrite Nat.sub_diag;reflexivity).
 destruct (Nat.ltb_spec x cur);try discriminate;destruct (Nat.leb_spec end_ x);[intros [= <- <-];eapply H;eauto;lia|].
 destruct (stop x end_ (hole x));cbn;try discriminate;intros [= <- <-];eapply H;eauto. Qed.
Theorem dense_without_holes disk cur end_ : seek (fun _=>Unsupported) (fun _=>Failure) cur end_=Some(cur,end_) /\ faithful_holes disk (seek (fun _=>Unsupported) (fun _=>Failure)).
Proof. split;[reflexivity|apply seek_holes;intros ? ? ? Bad;discriminate]. Qed.
Theorem hard_error_refuses data hole cur end_ : data cur=Failure \/ (exists d,data cur=Position d /\ cur<=d<end_ /\ hole d=Failure) -> seek data hole cur end_=None.
Proof. intros [D|(d&D&B&H)];unfold seek,classify;rewrite D;[reflexivity|]. destruct (Nat.ltb_spec d cur),(Nat.leb_spec end_ d);try lia;unfold stop;now rewrite H. Qed.
Lemma nth_error_seq_in a n i : i<n -> nth_error (seq a n) i=Some (a+i).
Proof. revert a i;induction n as [|n IH];intros a [|i] L;try lia;cbn;[now rewrite Nat.add_0_r|rewrite IH by lia;f_equal;lia]. Qed.
(* Characterize all safe aligned candidates in terms of the backing bytes,
   not a synthetic list of extents supplied by the caller. *)
Theorem import_on_file disk data hole read cap start end_ width next : honest disk data -> faithful_read disk read ->
 import_scan cap (seek data hole) read start end_ width=Some next -> start<=next<=end_ /\
 (forall k, next<=k*S width <-> start<=k*S width /\ forall addr, start<=addr<end_ -> disk addr=true -> addr<k*S width).
Proof. intros H R S;destruct (checked_import _ _ _ _ _ _ _ _ R (seek_holes _ _ _ H) S) as [B K];split;auto;intro k;rewrite K;split;intros [F Bytes];split;auto.
 - intros addr Range SetBit. specialize (Bytes (addr-start)). replace (start+(addr-start)) with addr in Bytes by lia. apply Bytes;unfold region;rewrite nth_error_map, nth_error_seq_in by lia. cbn;replace (start+(addr-start)) with addr by lia;now rewrite SetBit.
 - intros i Hit. assert (Len : i<end_-start) by (rewrite <-(region_length disk start (end_-start));apply nth_error_Some;congruence).
 unfold region in Hit;rewrite nth_error_map, nth_error_seq_in in Hit by assumption;cbn in Hit;apply Bytes;[lia|congruence]. Qed.
Definition data_position {A B} (branch:B->A->A->A) (back late:B) (bad done query:A) := branch back bad (branch late done query).
Definition hole_position {A B} (branch:B->A->A->A) (advances:B) (clipped bad:A) := branch advances clipped bad.
Lemma data_position_refines cur end_ d : data_position (fun b t f=>if b:bool then t else f) (d<?cur) (end_<=?d) Reject Finish (FindHole d)=classify cur end_ (Position d).
Proof. reflexivity. Qed.
Lemma hole_position_refines data end_ h : hole_position (fun b t f=>if b:bool then t else f) (data<?h) (Some (Nat.min h end_)) None=stop data end_ (Position h).
Proof. reflexivity. Qed.
Theorem torn_byte_preserved disk data hole read cap start end_ width next addr : honest disk data -> faithful_read disk read -> import_scan cap (seek data hole) read start end_ width=Some next -> start<=addr<end_ -> disk addr=true -> addr<next.
Proof. intros H R OK Range Bit;pose proof (same_as_full_read _ _ _ _ _ _ _ _ R (seek_holes _ _ _ H) OK) as Aligned;
 destruct (import_on_file _ _ _ _ _ _ _ _ _ H R OK) as (_&K);destruct (Abandoned.dense _ _ _) as [|last];unfold Abandoned.align_end in Aligned;subst next;
 [specialize (K 0)|specialize (K (S (last/S width)))];destruct (proj1 K (Nat.le_refl _)) as [_ B];eauto. Qed.
