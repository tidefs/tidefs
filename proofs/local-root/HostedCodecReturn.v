(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool.

Inductive stage := Unposted | Posted | Verified | Decoding | Reply | Failed.
Definition may_post (output completion live : bool) := output && completion && live.
Definition after_verify (checked : bool) := if checked then Verified else Failed.
Definition decode_step (live runnable : bool) :=
  if live then if runnable then Decoding else Verified else Failed.
Definition next_media (s : stage) := match s with Unposted => true | _ => false end.

Theorem no_post_without_output completion live : may_post false completion live = false.
Proof. reflexivity. Qed.
Theorem no_post_without_completion output live : may_post output false live = false.
Proof. destruct output; reflexivity. Qed.
Theorem saturated_decode_keeps_the_verified_frame : decode_step true false = Verified.
Proof. reflexivity. Qed.
Theorem decode_never_reposts live runnable : next_media (decode_step live runnable) = false.
Proof. destruct live, runnable; reflexivity. Qed.
Theorem expired_decode_cannot_reply runnable : decode_step false runnable = Failed.
Proof. reflexivity. Qed.

Print Assumptions no_post_without_output.
Print Assumptions no_post_without_completion.
Print Assumptions saturated_decode_keeps_the_verified_frame.
Print Assumptions decode_never_reposts.
Print Assumptions expired_decode_cannot_reply.
