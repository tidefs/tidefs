(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort RegisterFrame WriteProjection SlotPort SlotIdentity SlotCycle SlotStable ReceiptTree.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation flag s r := (Bits.single s.[r]) (only parsing).
Definition command_tag (s:state) := Bits.slice 688 128 s.[Command].
Definition command_record (s:state) := vect_app (vect_app (vect_app (command_tag s)
 (Bits.slice 817 64 s.[Command])) (Bits.slice 881 64 s.[Command])) (expected s).
Definition receipt_matches (s:state) (b:bits 1726) :=
 (valid 1212 b && valid 816 s.[Command]) && eq_word (Bits.slice 1213 512 b) (command_record s).
Definition invalid_start (b:bits 1726) :=
 let tag := Bits.slice 955 128 b in let join := valid 1083 b in
 (eq_word (Ob~(@eq_word 64 (Bits.slice 1084 64 b) (Bits.zeroes 64))) (Bits.slice 1083 1 b)) ||
 (join && (eq_word (Bits.slice 1148 64 b) (Bits.zeroes 64) ||
   (eq_word (Bits.slice 0 64 tag) (Bits.zeroes 64) || eq_word (Bits.slice 64 64 tag) (Bits.zeroes 64)))).
Definition pending (s:state) := negb (open_slot s) && negb (terminal s).
Definition beat_ready (s:state) := negb (stopped s) && (phase_is s 1 || phase_is s 2).
Definition wrong_beat (s:state) (b:bits 1726) :=
 (valid 7 s.[Beats] || mismatch (Bits.slice 261 6 b) (Bits.of_nat 6 32)) ||
 mismatch (Bits.slice 260 1 b) (Ob~(@eq_word 8 s.[Beats] (Bits.of_nat 8 127))).
Definition addressed_abort (s:state) (b:bits 1726) :=
 (pending s && valid 1725 b) && eq_word (Bits.slice 955 128 b) (command_tag s).
Definition receipt_listens (s:state) (b:bits 1726) :=
 let refuse := (open_slot s && valid 258 b) && invalid_start b in
 let stop := (addressed_abort s b || refuse) || ((beat_ready s && valid 257 b) && wrong_beat s b) in
 pending s && negb (stop || refuse).
Definition receipt_value (s:state) (b:bits 1726) := if valid 259 b then false else
 if open_slot s && valid 258 b then false else
 flag s ReceiptSeen || (receipt_listens s b && receipt_matches s b).
Local Opaque Bits.slice vect_extend_end beq_dec Bits.unsigned_gt vect_app.
Lemma receipt_projection_exact (s:state) b old : receipt_projection s b old = Some (Ob~(receipt_value s b)).
Proof.
 change ((if valid 259 b then Some (Ob~0) else
   Some (if open_slot s && valid 258 b then Ob~0 else Ob~(flag s ReceiptSeen || (receipt_listens s b && receipt_matches s b)))) =
   Some (Ob~(receipt_value s b))).
 unfold receipt_value. destruct (valid 259 b), (open_slot s && valid 258 b); reflexivity.
Qed.
