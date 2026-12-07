(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable SlotVerdict ReceiptWrite ReceiptCycle ReceiptOrigin.
Local Notation regs := (ContextEnv.(env_t) R).
Definition responder := forall p, Sig_denote (Sigma p).
Definition seen (s:regs) := Bits.single s.[ReceiptSeen].
Definition cmd (s:regs) := s.[Command].
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Section Capture.
Context (r:state) (ports:forall p, CSig_denote (lower_Sigma Sigma p)).
Definition bus := sample_word (offer r) (reply r ports).
Definition did_capture := match fire r ports with Some _ => load r bus | None => false end.
Local Opaque offer load input fire compiled_state receipt_listens receipt_matches backpressure sample_word.
(* Capture is a committed write, not a comparison of successive words. An
   identical command payload can therefore still start a new lifetime. *)
Lemma fired_sample l : fire r ports = Some l -> exists j,
 input r ports = Some(j,bus,CtxEmpty) /\ latest_write l Command = if load r bus then Some (payload bus) else None.
Proof. intro F. destruct (committed_word r ports l F) as (j & b & I & W).
 destruct (callback_exact r ports) as (k & _ & A). cbv zeta in A. fold (reply r ports) in A. fold bus in A.
 rewrite A in I. destruct (backpressure _ _); try discriminate. injection I as <- <-. exists k. auto.
Qed.
Local Opaque bus.
Lemma capture_is_write : did_capture = true <-> exists l w, fire r ports = Some l /\ latest_write l Command = Some w.
Proof. unfold did_capture. destruct (fire r ports) as [l|] eqn:F.
 - destruct (fired_sample l F) as (j & _ & W). destruct (load r bus).
   + split; [intros _; exists l,(payload bus); split; [reflexivity|exact W]|reflexivity].
   + split; [discriminate|]. intros (out & w & E & Write). injection E as <-. congruence.
 - split; [discriminate|intros (? & ? & E & _); discriminate].
Qed.
Lemma keep_word : did_capture = false -> next_word r ports = r.[Command].
Proof. unfold next_word,did_capture. destruct (fire r ports) as [l|] eqn:F.
 - destruct (fired_sample l F) as (j & A & _). rewrite A. intros N. now rewrite N.
 - destruct (input r ports) as [[[? ?] ?]|]; reflexivity.
Qed.
End Capture.
Definition capture_tick (s:regs) (io:responder) := did_capture (lower_r s) (lower_sigma io).
Definition release_tick (s:regs) (io:responder) := release_requested (offer (lower_r s)) (incoming s io).
Local Opaque offer load input fire compiled_state receipt_listens receipt_matches backpressure sample_word.
Lemma unchanged_command (s:regs) io : capture_tick s io = false -> cmd (compiled_state s io) = cmd s.
Proof. intro C. unfold cmd. rewrite circuit_cycle, low_cycle_word.
 exact (eq_trans (keep_word _ _ C) (lower_r_eqn s Command)). Qed.
Local Transparent load.
Lemma capture_value_clear (s:regs) b : load s b = true -> receipt_value s b = false.
Proof. unfold load,receipt_value. rewrite Bool.andb_true_iff. intros [Start _].
 change (open_slot s && valid 258 b = true) in Start. rewrite Start. destruct (valid 259 b); reflexivity. Qed.
Theorem compiled_capture_clears s io : capture_tick s io = true -> seen (compiled_state s io) = false.
Proof. unfold capture_tick, did_capture, seen. rewrite compiled_receipt. unfold latch_after. fold (bus (lower_r s) (lower_sigma io)).
 destruct (fire _ _); [|discriminate]. exact (capture_value_clear _ _). Qed.
Lemma retained_boundary s io : seen (compiled_state s io) = true ->
 capture_tick s io = false /\ release_tick s io = false /\ cmd (compiled_state s io) = cmd s.
Proof. intro V. assert (C:capture_tick s io = false).
 { destruct (capture_tick s io) eqn:E; [pose proof (compiled_capture_clears _ _ E); congruence|reflexivity]. }
 split; [exact C|]. split; [|exact (unchanged_command _ _ C)].
 destruct (release_tick s io) eqn:E; [|reflexivity]. destruct (compiled_retirement s io E) as [_ Clear].
 pose proof (eq_trans (eq_sym V) (f_equal Bits.single Clear)) as Bad. discriminate.
Qed.

(* Newest tick first, like the FrameJoin event history. Each tick evaluates
   the compiled register circuits on exactly the preceding register state. *)
Fixpoint run_ticks (s:regs) (h:list responder) : regs := match h with
 | [] => s | io::t => compiled_state (run_ticks s t) io end.
Fixpoint unbroken (s:regs) (h:list responder) : Prop := match h with
 | [] => True | io::t => unbroken s t /\ capture_tick (run_ticks s t) io = false /\ release_tick (run_ticks s t) io = false end.
Lemma run_append s late early : run_ticks s (late ++ early) = run_ticks (run_ticks s early) late.
Proof. induction late; cbn [app run_ticks]; congruence. Qed.
Lemma seen_lower (s:regs) : Bits.single (lower_r s).[ReceiptSeen] = seen s.
Proof. exact (f_equal (@Bits.single) (lower_r_eqn s ReceiptSeen)). Qed.
Lemma make_edge (s:regs) (io:responder) : seen s = false -> seen (compiled_state s io) = true -> edge s io.
Proof. intros Old New. split; [exact (eq_trans (seen_lower s) Old)|exact New]. Qed.
(* A genuine rising edge, not just another copy of a matching packet, must
   occur in this lifetime. In particular a stalled callback is not evidence. *)
Local Opaque capture_tick release_tick cmd seen.
Theorem seen_history (s:regs) h : seen s = false -> seen (run_ticks s h) = true ->
 exists late io early, h = late ++ io::early /\
 edge (run_ticks s early) io /\ unbroken (run_ticks s early) (late ++ [io]) /\
 cmd (run_ticks s h) = cmd (run_ticks s early).
Proof. intros Start. induction h as [|port rest IH]; cbn [run_ticks]; [congruence|]. intro New.
 destruct (retained_boundary _ _ New) as (Cap & Rel & Word).
 destruct (seen (run_ticks s rest)) eqn:Old.
 - destruct (IH eq_refl) as (late & io & early & Split & Edge & Window & Same).
   exists (port::late),io,early. split; [cbn [app]; now rewrite Split|]. split; [exact Edge|].
   split; [|exact (eq_trans Word Same)]. cbn [app unbroken]. split; [exact Window|].
   assert (At : run_ticks (run_ticks s early) (late ++ [io]) = run_ticks s rest).
   { rewrite Split, <- run_append, <- app_assoc. reflexivity. }
   exact (eq_rect _ (fun r:regs => capture_tick r port = false /\ release_tick r port = false)
     (conj Cap Rel) _ (eq_sym At)).
 - exists [],port,rest. split; [reflexivity|]. split.
   + exact (make_edge _ _ Old New).
   + split; [exact (conj I (conj Cap Rel))|exact Word].
Qed.
Local Transparent cmd.
Lemma record_from_word (s t:regs) : cmd s = cmd t -> command_record (lower_r s) = command_record (lower_r t).
Proof. intro E. exact (f_equal (fun w:bits 945 => vect_app
 (vect_app (vect_app (Bits.slice 688 128 w) (Bits.slice 817 64 w)) (Bits.slice 881 64 w))
 (Bits.slice 432 256 (Bits.slice 0 688 w)))
 (eq_trans (lower_r_eqn s Command) (eq_trans E (eq_sym (lower_r_eqn t Command))))). Qed.
Theorem stable_receipt_history (s:regs) h : seen s = false -> valid 390 (offer (lower_r (run_ticks s h))) = true ->
 exists late io early, h = late ++ io::early /\ edge (run_ticks s early) io /\
 unbroken (run_ticks s early) (late ++ [io]) /\ cmd (run_ticks s h) = cmd (run_ticks s early) /\
 valid 1212 (incoming (run_ticks s early) io) = true /\
 Bits.slice 1213 512 (incoming (run_ticks s early) io) = command_record (lower_r (run_ticks s h)).
Proof. intros Start Stable. destruct (proj1 (port_stable_iff _) Stable) as (_ & _ & _ & _ & _ & _ & _ & _ & _ & _ & _ & L).
 destruct (seen_history s h Start (eq_trans (eq_sym (seen_lower _)) L)) as (late & io & early & Split & Edge & Window & Word).
 destruct (compiled_receipt_origin _ _ Edge) as (_ & _ & _ & Rx & _ & Wire).
 exists late,io,early. exact (conj Split (conj Edge (conj Window (conj Word (conj Rx (eq_trans Wire (eq_sym (record_from_word _ _ Word)))))))).
Qed.
