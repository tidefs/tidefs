(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable SlotVerdict ReceiptLifetime
 BeatWrite EventCycle BeatCount BeatHistory FrameFlags FlagCycle FrameLayout.
Local Notation regs := (ContextEnv.(env_t) R).
Definition clean_flags (s:regs) := Bits.single s.[BadHeader] = false /\ Bits.single s.[BadPadding] = false.
(* Newest word first, as in frame_words: the index of the head is the
   number of earlier accepted words, not the number of clock edges. *)
Fixpoint layout_words (c:bits 945) (words:list (bits 256)) : Prop := match words with
 | [] => True | w::older => layout_word c (N.of_nat (List.length older)) w /\ layout_words c older end.
Definition outcome (s:regs) io := match event s io with
 | StartFrame => True | Quiet => clean_flags s | Data w => clean_flags s /\
   ((payload_length (cmd s) <= 4032)%N -> layout_word (cmd s) (count s) w) end.
Local Opaque compiled_state event classify layout_word.
Lemma clean_step (s:regs) io : clean_flags (compiled_state s io) -> outcome s io.
Proof. intros [H P]. pose proof (compiled_header s io) as C. pose proof (compiled_padding s io) as D.
 change ((compiled_state s io).[BadHeader] = match flag_write FrameCheck.header_error (lower_r s) (event s io) None with
   Some v => v | None => (lower_r s).[BadHeader] end) in C.
 change ((compiled_state s io).[BadPadding] = match flag_write FrameCheck.padding_error (lower_r s) (event s io) None with
   Some v => v | None => (lower_r s).[BadPadding] end) in D.
 pose proof (eq_trans (eq_sym (f_equal Bits.single C)) H) as HV.
 pose proof (eq_trans (eq_sym (f_equal Bits.single D)) P) as PV.
 unfold outcome. destruct (event s io) as [| |w] eqn:E; cbn [flag_write] in HV,PV.
 - split; [exact (eq_trans (eq_sym (f_equal Bits.single (lower_r_eqn s BadHeader))) HV)
          |exact (eq_trans (eq_sym (f_equal Bits.single (lower_r_eqn s BadPadding))) PV)].
 - exact I.
 - destruct (data_layout (lower_r s) w HV PV) as (A & B & Layout).
   split; [split; [exact (eq_trans (eq_sym (f_equal Bits.single (lower_r_eqn s BadHeader))) A)
                  |exact (eq_trans (eq_sym (f_equal Bits.single (lower_r_eqn s BadPadding))) B)]|].
   destruct (data_pins _ _ _ E) as (Bound & _).
   specialize (Layout Bound). unfold count,cmd. exact (eq_rect _ (fun c => (payload_length c <= 4032)%N -> layout_word c (Bits.to_N s.[Beats]) w)
    (eq_rect _ (fun v:bits 8 => (payload_length (lower_r s).[Command] <= 4032)%N -> layout_word (lower_r s).[Command] (Bits.to_N v) w)
     Layout _ (lower_r_eqn s Beats)) _ (lower_r_eqn s Command)).
Qed.
Lemma held_cmd (s:regs) io : event s io <> StartFrame -> cmd (compiled_state s io) = cmd s.
Proof. intro No. apply unchanged_command. destruct (capture_tick s io) eqn:C; [exfalso; apply No, (proj2 (event_capture _ _)), C|reflexivity]. Qed.
Local Opaque clean_flags payload_length.
Theorem checked_words s h : count s = 0%N -> let last := run_ticks s h in
 clean_flags last -> (payload_length (cmd last) <= 4032)%N -> layout_words (cmd last) (frame_words s h).
Proof. intro Zero. induction h as [|io t IH]; [intros; exact I|].
 cbn [run_ticks frame_words]. set (a := run_ticks s t) in *. intros Clean Length.
 pose proof (clean_step _ _ Clean) as Step. unfold outcome in Step. destruct (event a io) as [| |w] eqn:E; cbn [observe layout_words].
 - assert (Kept:cmd (compiled_state a io) = cmd a) by (apply held_cmd; rewrite E; discriminate).
   rewrite Kept in Length |- *. exact (IH Step Length).
 - exact I.
 - assert (Kept:cmd (compiled_state a io) = cmd a) by (apply held_cmd; rewrite E; discriminate).
   rewrite Kept in Length |- *. destruct Step as [Before Word]. split; [|exact (IH Before Length)].
   exact (eq_rect _ (fun n => layout_word (cmd a) n w) (Word Length) _ (frame_count_history s t Zero)).
Qed.
(* Unpack status at a single register state before instantiating the trace. *)
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Transparent payload_length.
Lemma qualified_flags (r:state) : qualified r -> (Bits.to_N (field r 16 32) <= 4032)%N /\ Bits.single r.[BadHeader] = false /\ Bits.single r.[BadPadding] = false.
Proof. unfold qualified. tauto. Qed.
Lemma extent_field (r:state) : Bits.to_N (field r 16 32) = payload_length r.[Command].
Proof. unfold payload_length,manifest_part,field. reflexivity. Qed.
Lemma lower_command (s:regs) : (lower_r s).[Command] = cmd s.
Proof. exact (lower_r_eqn s Command). Qed.
Local Opaque payload_length cmd.
Lemma extent_eq (s:regs) : Bits.to_N (field (lower_r s) 16 32) = payload_length (cmd s).
Proof. exact (eq_trans (extent_field (lower_r s)) (f_equal payload_length (lower_command s))). Qed.
Lemma bh_eq (s:regs) : Bits.single (lower_r s).[BadHeader] = Bits.single s.[BadHeader].
Proof. exact (f_equal Bits.single (lower_r_eqn s BadHeader)). Qed.
Lemma bp_eq (s:regs) : Bits.single (lower_r s).[BadPadding] = Bits.single s.[BadPadding].
Proof. exact (f_equal Bits.single (lower_r_eqn s BadPadding)). Qed.
Lemma project_bounds (r:state) : valid 390 (offer r) = true -> (Bits.to_N (field r 16 32) <= 4032)%N /\ Bits.single r.[BadHeader] = false /\ Bits.single r.[BadPadding] = false.
Proof. intro H. exact (qualified_flags r (proj1 (port_stable_iff r) H)). Qed.
Lemma stable_flags (s:regs) : valid 390 (offer (lower_r s)) = true -> clean_flags s /\ (payload_length (cmd s) <= 4032)%N.
Proof. intro H. destruct (project_bounds (lower_r s) H) as (L & Hdr & Pad).
 split; [split; [exact (eq_trans (eq_sym (bh_eq s)) Hdr)|exact (eq_trans (eq_sym (bp_eq s)) Pad)]|].
 exact (eq_rect _ (fun n => (n <= 4032)%N) L _ (extent_eq s)). Qed.
Lemma count_start s io : capture_tick s io = true -> count (compiled_state s io) = 0%N.
Proof. intro Cap. rewrite count_next,(proj2 (event_capture _ _) Cap). reflexivity. Qed.
Theorem stable_frame_layout (s:regs) io h : capture_tick s io = true -> let fresh := compiled_state s io in
 let last := run_ticks fresh h in valid 390 (offer (lower_r last)) = true ->
 let words := frame_words fresh h in List.length words = 128 /\ layout_words (cmd last) words.
Proof. intros Cap fresh last Stable. split; [exact (stable_after_capture _ _ _ Cap Stable)|].
 destruct (stable_flags last Stable) as [Clean Length]. exact (checked_words fresh h (count_start _ _ Cap) Clean Length).
Qed.
