(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import TypedSemantics.
Require Import FrameVerify VerifyReplay.
Local Open Scope N_scope.
(* Fault injection at the register boundary, not a purported normal hash
   trace: the hash engine asks for more input after the frame is full. *)
Definition extra_beat n :=
 let contents (r:reg) : R r := match r with
   | Beats => Bits.of_N 8 n | Hash FrameHash.Phase => Bits.of_N 3 1 | _ => Bits.zero end in
 let after := clock (ContextEnv.(create) contents) (not_valid 2) (noise 0 2 32) in
 Bits.single after.[BadSize] && N.eqb (Bits.to_N after.[Beats]) n.
Example reject_129th_beat : extra_beat 128 = true. Proof. vm_compute. reflexivity. Qed.
Example reject_counter_wrap : extra_beat 255 = true. Proof. vm_compute. reflexivity. Qed.
