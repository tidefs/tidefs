(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort SlotPort SlotIdentity SlotRetire.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation flag s r := (Bits.single s.[r]) (only parsing).
(* Give wide comparisons their vector decision procedure explicitly: do not
   ask typeclass search to synthesize an instance per bit of the digest. *)
Definition eq_word {n} (x y:bits n) := @beq_dec _ (@EqDec_vect bool n EqDec_bool) x y.
Definition phase_is (s:state) n := @eq_word 3 s.[hphase] (Bits.of_nat 3 n).
Definition stopped (s:state) := (flag s BadSize || flag s Refused) || flag s Aborted.
Definition completed (s:state) := negb (stopped s) && phase_is s 4.
Definition field (s:state) off n := Bits.slice off n (Bits.slice 0 688 s.[Command]).
Definition byte_count (s:state) := Bits.extend_end (vect_app (Bits.zeroes 5) s.[Beats]) 32 false.
Definition expected (s:state) := field s 432 256.
Definition mismatch {n} (x y:bits n) := negb (eq_word x y).
Definition wrong_kind (s:state) := mismatch (field s 0 16) (Bits.of_nat 16 1) &&
                                   mismatch (field s 0 16) (Bits.of_nat 16 2).
Definition excessive (s:state) := Bits.unsigned_gt (field s 16 32) (Bits.of_nat 32 4032).
Definition verdict_word (s:state) : bits 3 :=
 if mismatch (byte_count s) (Bits.of_nat 32 4096) then Bits.of_nat 3 1 else
 if excessive s then Bits.of_nat 3 2 else
 if flag s BadHeader || wrong_kind s then Bits.of_nat 3 3 else
 if flag s BadPadding then Bits.of_nat 3 4 else
 if phase_is s 4 then
   if @eq_word 256 s.[Hash FrameHash.CV] (expected s) then Bits.of_nat 3 0 else Bits.of_nat 3 5
 else Bits.of_nat 3 6.
Definition checked_word (s:state) := if completed s then verdict_word s else Bits.of_nat 3 6.
Definition stable (s:state) := ((completed s && @eq_word 3 (checked_word s) (Bits.of_nat 3 0))
  && valid 816 s.[Command]) && flag s ReceiptSeen.
Definition terminal (s:state) := (stopped s || stable s) ||
 (completed s && (negb (valid 816 s.[Command]) || mismatch (checked_word s) (Bits.of_nat 3 0))).
Definition status_code (s:state) := if flag s Aborted then Bits.of_nat 3 7 else
 if flag s Refused then Bits.of_nat 3 6 else if flag s BadSize then Bits.of_nat 3 1 else
 if terminal s then checked_word s else Bits.of_nat 3 6.
Definition digest_word (s:state) := if terminal s && (completed s || (flag s Aborted && flag s AbortHasDigest))
 then s.[Hash FrameHash.CV] else Bits.zeroes 256.
Definition status_layout (d:bits 256) (code:bits 3) (held ready idle stable done_:bool) : bits 264 :=
 vect_app (vect_app (vect_app (vect_app (vect_app (vect_app d code) (Ob~held)) (Ob~ready)) (Ob~idle)) (Ob~stable)) (Ob~done_).
(* Reduce typechecking once, before reasoning symbolically about registers. *)
Definition busy_tree := Eval vm_compute in (lower_action busy_status).
Lemma busy_tree_exact : lower_action busy_status = busy_tree.
Proof. vm_compute; reflexivity. Qed.
Local Opaque Bits.slice vect_extend_end beq_dec Bits.unsigned_gt vect_app.
Lemma busy_layout (s:state) : obs s (lower_action busy_status) CtxEmpty =
 status_layout (digest_word s) (status_code s) (terminal s)
 (negb (stopped s) && (phase_is s 1 || phase_is s 2)) (open_slot s) (stable s) (completed s).
Proof. rewrite busy_tree_exact. reflexivity. Qed.

(* Project the top control bit through the two concatenations, without
   expanding the 256-bit payload or relying on example tag values. *)
Lemma front_bits {m n} (x:bits m) (y:bits n) off k : off+k <= m ->
 Bits.slice off k (vect_app x y) = Bits.slice off k x.
Proof. intro H. rewrite (@slice_front m n _ off k H), vect_firstn_plus_app. reflexivity. Qed.
Lemma ctl_last {n} off (v:bits n) : off+4 <= n -> valid (off+3) v = valid 3 (Bits.slice off 4 v).
Proof. intro H. unfold valid. rewrite !first_wire, !slice_list by lia.
 rewrite skipn_firstn, skipn_skipn. replace (3+off) with (off+3) by lia.
 now destruct (skipn (off+3) (vect_to_list v)). Qed.
Lemma port_stable_bit (s:state) : valid 390 (offer s) = valid 262 (status s).
Proof. pose proof (pack_slices (Bits.slice 0 259 (status s)) (offered_tag s)
 (Bits.slice 259 4 (status s)) (offered_ticket s)) as P. cbv zeta in P.
 rewrite <- offered_word in P. destruct P as (_ & C & _).
 exact (eq_trans (@ctl_last 455 387 (offer s) ltac:(lia))
  (eq_trans (f_equal (@valid 4 3) C) (eq_sym (@ctl_last 264 259 (status s) ltac:(lia))))).
Qed.
Lemma layout_bit d c h r i b f : valid 262 (status_layout d c h r i b f) = b.
Proof. unfold valid,status_layout. rewrite (@front_bits 263 1 _ _ 262 1) by lia. rewrite (@slice_concat_r 262 1). reflexivity. Qed.
Local Transparent beq_dec Bits.slice.
Local Opaque checked_available busy_status.
Lemma status_select (s:state) : status s = if open_slot s then idle_status else obs s (lower_action busy_status) CtxEmpty.
Proof. unfold status,stat,closed_status. cbn [lower_action obs]. now rewrite observed_available. Qed.
Lemma phase_exclusive (s:state) : open_slot s = true -> completed s = false.
Proof. unfold open_slot, completed. rewrite Bool.andb_true_iff. intros [_ H]. apply beq_dec_iff in H.
 unfold phase_is. rewrite H. destruct (negb (stopped s)); reflexivity. Qed.
Lemma stable_pin (s:state) : valid 390 (offer s) = stable s.
Proof. rewrite port_stable_bit,status_select. destruct (open_slot s) eqn:E.
 - unfold stable. rewrite (phase_exclusive _ E). reflexivity.
 - rewrite busy_layout. apply layout_bit.
Qed.

Lemma layout_low d c h r i b f : Bits.slice 0 259 (status_layout d c h r i b f) = vect_app d c.
Proof. unfold status_layout. rewrite (@front_bits 263 1 _ _ 0 259), (@front_bits 262 1 _ _ 0 259), (@front_bits 261 1 _ _ 0 259), (@front_bits 260 1 _ _ 0 259), (@front_bits 259 1 _ _ 0 259) by lia. apply slice_full. Qed.
Lemma layout_held d c h r i b f : valid 259 (status_layout d c h r i b f) = h.
Proof. unfold status_layout,valid. rewrite (@front_bits 263 1 _ _ 259 1), (@front_bits 262 1 _ _ 259 1), (@front_bits 261 1 _ _ 259 1), (@front_bits 260 1 _ _ 259 1) by lia. rewrite (@slice_concat_r 259 1). reflexivity. Qed.
Lemma port_held_bit (s:state) : valid 387 (offer s) = valid 259 (status s).
Proof. pose proof (pack_slices (Bits.slice 0 259 (status s)) (offered_tag s)
 (Bits.slice 259 4 (status s)) (offered_ticket s)) as P. cbv zeta in P.
 rewrite <- offered_word in P. destruct P as (_ & C & _).
 exact (eq_trans (@ctl_valid 455 387 (offer s) ltac:(lia))
  (eq_trans (f_equal (@vect_hd bool 3) C) (eq_sym (@ctl_valid 264 259 (status s) ltac:(lia))))).
Qed.
Lemma port_low (s:state) : Bits.slice 0 259 (offer s) = Bits.slice 0 259 (status s).
Proof. rewrite offered_word. unfold pack_offer.
 rewrite (@front_bits 391 64 _ _ 0 259), (@front_bits 387 4 _ _ 0 259) by lia.
 exact (@slice_concat_l 259 128 _ _). Qed.
