(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Definition stat := lower_action closed_status.
Definition fmt := lower_action checked_format.
Definition offer (s:state) := obs s (lower_action checked_offer) CtxEmpty.
Definition status (s:state) := obs s stat CtxEmpty.
Definition valid {n} (off:nat) (v:bits n) := Bits.single (Bits.slice off 1 v).
Definition has_result (s:state) := valid 259 (status s).
Definition offered_tag (s:state) := if has_result s then Bits.slice 688 128 s.[Command] else Bits.zeroes 128.
Definition offered_ticket (s:state) := if has_result s && valid 816 s.[Command]
 then Bits.slice 817 64 s.[Command] else Bits.zeroes 64.
Definition pack_offer (lo:bits 259) (tag:bits 128) (ctl:bits 4) (ticket:bits 64) :=
 vect_app (vect_app (vect_app lo tag) ctl) ticket.
Lemma format_exact (s:state) (v:bits 264) : obs s fmt (CtxCons 264 v CtxEmpty) =
 pack_offer (Bits.slice 0 259 v) (if valid 259 v then Bits.slice 688 128 s.[Command] else Bits.zeroes 128)
 (Bits.slice 259 4 v) (if valid 259 v && valid 816 s.[Command] then Bits.slice 817 64 s.[Command] else Bits.zeroes 64).
Proof. reflexivity. Qed.
Lemma offer_read_only : read_only (lower_action checked_offer) = true.
Proof. vm_compute; reflexivity. Qed.
Local Opaque checked_format closed_status.
Lemma offered_word (s:state) : offer s = pack_offer (Bits.slice 0 259 (status s)) (offered_tag s)
 (Bits.slice 259 4 (status s)) (offered_ticket s).
Proof. unfold offer, checked_offer; cbn [lower_action obs]. exact (format_exact s (status s)). Qed.
Lemma pack_slices lo tag ctl ticket : let p := pack_offer lo tag ctl ticket in
 Bits.slice 259 128 p = tag /\ Bits.slice 387 4 p = ctl /\ Bits.slice 391 64 p = ticket.
Proof.
 cbv zeta; unfold pack_offer. split.
 - rewrite (@slice_front 391 64 _ 259 128) by lia. rewrite vect_firstn_plus_app.
   rewrite (@slice_front 387 4 _ 259 128) by lia. rewrite vect_firstn_plus_app. exact (@slice_concat_r 259 128 lo tag).
 - split; [rewrite (@slice_front 391 64 _ 387 4) by lia; rewrite vect_firstn_plus_app; exact (@slice_concat_r 387 4 _ ctl)|exact (@slice_concat_r 391 64 _ ticket)].
Qed.

(* Use lists only to prove the wiring equation, not to evaluate the port. *)
Lemma slice_list {n} off k (w:bits n) : off+k <= n ->
 vect_to_list (Bits.slice off k w) = firstn k (skipn off (vect_to_list w)).
Proof.
 intro H. unfold Bits.slice. rewrite (vect_extend_end_firstn_simpl _ _ _ (Nat.min_l k (n-off) ltac:(lia))).
 now rewrite vect_to_list_eq_rect, vect_to_list_firstn, vect_to_list_skipn.
Qed.
Lemma first_wire n (w:bits (S n)) : Bits.hd w = List.hd false (vect_to_list w).
Proof. reflexivity. Qed.
Lemma ctl_valid n off (w:bits n) : off+4 <= n -> valid off w = Bits.hd (Bits.slice off 4 w).
Proof.
 intro H. unfold valid. rewrite !first_wire, !slice_list by lia.
 now destruct (skipn off (vect_to_list w)).
Qed.
Local Opaque offer status.
Theorem port_identity (s:state) : let w := offer s in
 Bits.slice 259 128 w = (if valid 387 w then Bits.slice 688 128 s.[Command] else Bits.zeroes 128) /\
 Bits.slice 391 64 w = (if valid 387 w && valid 816 s.[Command] then Bits.slice 817 64 s.[Command] else Bits.zeroes 64).
Proof.
 cbv zeta. pose proof (pack_slices (Bits.slice 0 259 (status s)) (offered_tag s)
     (Bits.slice 259 4 (status s)) (offered_ticket s)) as P. cbv zeta in P.
 rewrite <- offered_word in P. destruct P as (T & C & W).
 assert (V : valid 387 (offer s) = has_result s).
 { unfold has_result. exact (eq_trans (@ctl_valid 455 387 (offer s) ltac:(lia))
     (eq_trans (f_equal (@vect_hd bool 3) C) (eq_sym (@ctl_valid 264 259 (status s) ltac:(lia))))). }
 rewrite V. split; assumption.
Qed.
