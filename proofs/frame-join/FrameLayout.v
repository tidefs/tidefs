(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify SlotPort SlotIdentity SlotStable SlotVerdict FrameFlags.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
(* Disk layout, independent of the comparator, sampled bus and flags. *)
Definition manifest_part (command:bits 945) off size := Bits.slice off size (Bits.slice 0 688 command).
Definition payload_length command := Bits.to_N (manifest_part command 16 32).
Definition first_word command := vect_app (vect_app (vect_app (vect_app
 (Bits.of_N 64 0x004d524645444954) (Bits.of_nat 16 1)) (manifest_part command 0 16))
 (manifest_part command 16 32)) (manifest_part command 48 128).
Definition second_word command := vect_app (vect_app (manifest_part command 176 64) (manifest_part command 240 64))
 (manifest_part command 304 128).
Definition layout_word command (index:N) (word:bits 256) : Prop :=
 (index = 0%N -> word = first_word command) /\ (index = 1%N -> word = second_word command) /\
 (forall lane, lane < 32 -> (64 + payload_length command <= 32*index + N.of_nat lane)%N ->
              Bits.slice (8*lane) 8 word = Bits.zeroes 8).
Local Opaque Bits.slice beq_dec vect_app Bits.plus Bits.unsigned_ge.
Lemma pin_header0 s w : FrameCheck.eval (pins s w) FrameCheck.header0 = first_word s.[Command]. Proof. reflexivity. Qed.
Lemma pin_header1 s w : FrameCheck.eval (pins s w) FrameCheck.header1 = second_word s.[Command]. Proof. reflexivity. Qed.
Lemma high_and r (a b:FrameCheck.wire 1) : FrameCheck.high r (CAnd a b) = (FrameCheck.high r a && FrameCheck.high r b). Proof. reflexivity. Qed.
Lemma high_eq {n} r (a b:FrameCheck.wire n) : FrameCheck.high r (FrameCheck.eqw a b) = eq_word (FrameCheck.eval r a) (FrameCheck.eval r b). Proof. reflexivity. Qed.
Lemma high_ne {n} r (a b:FrameCheck.wire n) : FrameCheck.high r (FrameCheck.ne a b) = mismatch (FrameCheck.eval r a) (FrameCheck.eval r b). Proof. reflexivity. Qed.
Lemma header_clean (s:state) w : FrameCheck.high (pins s w) FrameCheck.header_error = false ->
 Bits.single s.[BadHeader] = false /\
 (Bits.to_N (Bits.slice 0 7 s.[Beats]) = 0%N -> w = first_word s.[Command]) /\
 (Bits.to_N (Bits.slice 0 7 s.[Beats]) = 1%N -> w = second_word s.[Command]).
Proof.
 unfold FrameCheck.header_error. rewrite !FrameCheck.high_or,!high_and,!high_eq,!high_ne,pin_header0,pin_header1.
 match goal with |- _ -> ?rhs => change ((Bits.single s.[BadHeader] || ((eq_word (Bits.slice 0 7 s.[Beats]) (Bits.of_nat 7 0) && mismatch w (first_word s.[Command])) ||
 (eq_word (Bits.slice 0 7 s.[Beats]) (Bits.of_nat 7 1) && mismatch w (second_word s.[Command])))) = false -> rhs) end.
 rewrite !Bool.orb_false_iff,!Bool.andb_false_iff. intros [Old [A B]]. split; [exact Old|].
 split; intro V; unfold mismatch in *; [destruct A as [I|D]|destruct B as [I|D]];
 try (rewrite Bool.negb_false_iff,eq_word_iff in D; exact D);
 exfalso; match type of I with ?cmp = false => assert (N:cmp=true) by (apply eq_word_iff,numeric_eq; exact V) end; congruence.
Qed.
Definition lane_address (index:bits 7) lane := Bits.app (Bits.zeroes 20) (Bits.app index (Bits.of_nat 5 lane)).
Lemma address_exact ix lane : lane < 32 -> Bits.to_N (lane_address ix lane) = (32*Bits.to_N ix + N.of_nat lane)%N.
Proof. intro L. unfold lane_address,Bits.of_nat. rewrite !Bits.to_N_app,Bits.to_N_zeroes,Bits.to_N_of_N_lt by (change (N.of_nat lane < 32)%N; lia).
 change (0*4096 + (Bits.to_N ix * 32 + N.of_nat lane) = 32*Bits.to_N ix + N.of_nat lane)%N. lia. Qed.
Local Transparent Bits.unsigned_ge.
Lemma ge_at {n} (x y:bits n) : Bits.unsigned_ge x y = false -> (Bits.to_N x < Bits.to_N y)%N.
Proof. unfold Bits.unsigned_ge,Bits.lift_comparison. destruct (N.compare_spec (Bits.to_N x) (Bits.to_N y)); cbn [Bits.is_ge Bits.comparison_beq]; intuition discriminate. Qed.
Lemma stop_exact (c:bits 945) : (payload_length c <= 4032)%N ->
 Bits.to_N (Bits.plus (Bits.of_nat 32 64) (manifest_part c 16 32)) = (64+payload_length c)%N.
Proof. intro L. rewrite Bits.to_N_plus. change (((64+payload_length c) mod 4294967296)%N = (64+payload_length c)%N). now apply N.mod_small; lia. Qed.
Lemma padding_lane s w lane : FrameCheck.high (pins s w) (FrameCheck.bad_lane lane) = false -> lane < 32 ->
 (payload_length s.[Command] <= 4032)%N ->
 (64+payload_length s.[Command] <= 32*Bits.to_N (Bits.slice 0 7 s.[Beats]) + N.of_nat lane)%N -> Bits.slice (8*lane) 8 w = Bits.zeroes 8.
Proof.
 match goal with |- _ -> ?rhs => change ((Bits.unsigned_ge (lane_address (Bits.slice 0 7 s.[Beats]) lane)
 (Bits.plus (Bits.of_nat 32 64) (manifest_part s.[Command] 16 32)) && mismatch (Bits.slice (8*lane) 8 w) (Bits.zeroes 8)) = false -> rhs) end.
 rewrite Bool.andb_false_iff. intros [Pos|Zero] Lane Length Beyond.
 - apply ge_at in Pos. rewrite address_exact,stop_exact in Pos by assumption. exact (False_rect _ (N.lt_irrefl _ (N.lt_le_trans _ _ _ Pos Beyond))).
 - unfold mismatch in Zero. now rewrite Bool.negb_false_iff,eq_word_iff in Zero.
Qed.
Local Transparent Bits.slice.
Lemma index_exact (v:bits 8) : (Bits.to_N v < 128)%N -> Bits.to_N (Bits.slice 0 7 v) = Bits.to_N v.
Proof. destruct v as [a [b [c [d [e [f [g [h []]]]]]]]]. destruct h,g,f,e,d,c,b,a; cbn; intuition discriminate. Qed.
Lemma data_layout (s:state) w : FrameCheck.high (pins s w) FrameCheck.header_error = false ->
 FrameCheck.high (pins s w) FrameCheck.padding_error = false ->
 Bits.single s.[BadHeader] = false /\ Bits.single s.[BadPadding] = false /\
 ((Bits.to_N s.[Beats] < 128)%N -> (payload_length s.[Command] <= 4032)%N -> layout_word s.[Command] (Bits.to_N s.[Beats]) w).
Proof. intros H P. apply header_clean in H as (Old & A & B).
 destruct (proj1 (FrameCheck.padding_clean_iff _) P) as (Pad & All). split; [exact Old|]. split; [exact Pad|].
 intros Bound Length. refine (eq_rect _ (fun n => layout_word s.[Command] n w) _ _ (index_exact _ Bound)).
 split; [exact A|]. split; [exact B|]. intros i I. exact (padding_lane _ _ _ (All i I) I Length).
Qed.
