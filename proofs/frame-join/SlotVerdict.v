(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify SlotPort SlotIdentity SlotStable.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation flag s r := (Bits.single s.[r]) (only parsing).

(* Specification in terms of actual register values, not the output bits.
   Header/padding here are accumulators; this says nothing about their history. *)
Definition qualified (s:state) : Prop :=
 s.[hphase] = Bits.of_nat 3 4 /\ flag s BadSize = false /\ flag s Refused = false /\ flag s Aborted = false /\
 Bits.to_N s.[Beats] = 128%N /\ (Bits.to_N (field s 16 32) <= 4032)%N /\
 (field s 0 16 = Bits.of_nat 16 1 \/ field s 0 16 = Bits.of_nat 16 2) /\
 flag s BadHeader = false /\ flag s BadPadding = false /\ s.[Hash FrameHash.CV] = expected s /\
 valid 816 s.[Command] = true /\ flag s ReceiptSeen = true.
Lemma eq_word_iff {n} (x y:bits n) : eq_word x y = true <-> x = y.
Proof. apply beq_dec_iff. Qed.
Lemma numeric_eq {n} (x y:bits n) : x = y <-> Bits.to_N x = Bits.to_N y.
Proof. split; [intros ->; reflexivity|apply Bits.to_N_inj]. Qed.
Lemma full_count s : mismatch (byte_count s) (Bits.of_nat 32 4096) = false <-> Bits.to_N s.[Beats] = 128%N.
Proof. unfold mismatch. rewrite Bool.negb_false_iff, eq_word_iff.
 rewrite numeric_eq. unfold byte_count. rewrite to_N_extend_end_false,Bits.to_N_app,Bits.to_N_zeroes.
 change ((Bits.to_N s.[Beats] * 32 + 0 = 4096)%N <-> Bits.to_N s.[Beats] = 128%N). lia.
Qed.
Lemma unsigned_bound {n} (x y:bits n) : Bits.unsigned_gt x y = false <-> (Bits.to_N x <= Bits.to_N y)%N.
Proof. unfold Bits.unsigned_gt, Bits.lift_comparison.
 destruct (N.compare_spec (Bits.to_N x) (Bits.to_N y)); cbn [Bits.is_gt Bits.comparison_beq]; intuition lia. Qed.
Lemma length_ok s : excessive s = false <-> (Bits.to_N (field s 16 32) <= 4032)%N.
Proof. unfold excessive. rewrite unsigned_bound. reflexivity. Qed.
Lemma kind_ok s : wrong_kind s = false <-> field s 0 16 = Bits.of_nat 16 1 \/ field s 0 16 = Bits.of_nat 16 2.
Proof. unfold wrong_kind,mismatch. rewrite Bool.andb_false_iff,!Bool.negb_false_iff,!eq_word_iff. reflexivity. Qed.
Lemma mux_success size length header pad done_ match_ :
 (if size:bool then Bits.of_nat 3 1 else if length:bool then Bits.of_nat 3 2 else
  if header:bool then Bits.of_nat 3 3 else if pad:bool then Bits.of_nat 3 4 else
  if done_:bool then if match_:bool then Bits.of_nat 3 0 else Bits.of_nat 3 5 else Bits.of_nat 3 6) = Bits.of_nat 3 0 <->
 size=false /\ length=false /\ header=false /\ pad=false /\ done_=true /\ match_=true.
Proof. destruct size,length,header,pad,done_,match_; intuition discriminate. Qed.
Lemma success_checks s : verdict_word s = Bits.of_nat 3 0 <->
 Bits.to_N s.[Beats] = 128%N /\ (Bits.to_N (field s 16 32) <= 4032)%N /\
 (flag s BadHeader = false /\ (field s 0 16 = Bits.of_nat 16 1 \/ field s 0 16 = Bits.of_nat 16 2)) /\
 flag s BadPadding = false /\ s.[hphase] = Bits.of_nat 3 4 /\ s.[Hash FrameHash.CV] = expected s.
Proof. unfold verdict_word. rewrite mux_success,full_count,length_ok,Bool.orb_false_iff,kind_ok.
 unfold phase_is. now rewrite !eq_word_iff. Qed.
Lemma stable_parts s : stable s = true <-> completed s = true /\ verdict_word s = Bits.of_nat 3 0 /\
 valid 816 s.[Command] = true /\ flag s ReceiptSeen = true.
Proof. unfold stable,checked_word. rewrite !Bool.andb_true_iff,eq_word_iff.
 destruct (completed s); intuition discriminate. Qed.
Theorem port_stable_iff s : valid 390 (offer s) = true <-> qualified s.
Proof. rewrite stable_pin,stable_parts,success_checks. unfold qualified,completed,stopped,phase_is.
 rewrite Bool.andb_true_iff,Bool.negb_true_iff,!Bool.orb_false_iff,eq_word_iff. tauto. Qed.

(* The advertised payload, not just the stable bit. The low 259 bits contain
   the 256-bit digest followed by the three-bit verdict. *)
Theorem stable_payload s : valid 390 (offer s) = true ->
 valid 387 (offer s) = true /\ Bits.slice 0 259 (offer s) = vect_app (expected s) (Bits.zeroes 3) /\
 Bits.slice 259 128 (offer s) = Bits.slice 688 128 s.[Command] /\
 Bits.slice 391 64 (offer s) = Bits.slice 817 64 s.[Command].
Proof.
 intro P. pose proof (proj1 (port_stable_iff s) P) as Q. unfold qualified in Q.
 destruct Q as (_ & B & Rf & Ab & _ & _ & _ & _ & _ & Digest & J & _).
 rewrite stable_pin in P. destruct (proj1 (stable_parts s) P) as (C & V & _).
 assert (O : open_slot s = false).
 { destruct (open_slot s) eqn:E; [rewrite (phase_exclusive _ E) in C; discriminate|reflexivity]. }
 assert (T : terminal s = true) by (unfold terminal; rewrite P, Bool.orb_true_r; reflexivity).
 assert (H : valid 387 (offer s) = true) by
  (rewrite port_held_bit,status_select,O,busy_layout,layout_held; exact T).
 pose proof (port_identity s) as I. cbv zeta in I. rewrite H,J in I.
 split; [exact H|]. split; [|exact I].
 rewrite port_low,status_select,O,busy_layout,layout_low.
 unfold digest_word,status_code,checked_word. now rewrite Ab,Rf,B,T,C,V,Digest.
Qed.
