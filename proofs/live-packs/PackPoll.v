(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The scheduler has one pack service. Active work or an absent report
   retains the old pacing; a successful idle tick permits a longer park. *)
Definition wait_ms (more : option bool) :=
  match more with Some false => 250 | _ => 25 end.

Theorem active_or_unreported_retains_original_pacing more :
  more <> Some false -> wait_ms more = 25.
Proof. destruct more as [[|]|]; simpl; intro H; try reflexivity; tauto. Qed.

Theorem idle_resamples_at_a_finite_interval : wait_ms (Some false) = 250.
Proof. reflexivity. Qed.

(* A stop signal publishes the flag and unparks; park consumes a wake
   token even if it arrived before the park. The loop tests stop again
   before dispatch. Neither parking nor the token grants I/O authority. *)
Definition dispatch_after_wait (stopped : bool) := negb stopped.

Theorem stop_wakeup_does_not_dispatch : dispatch_after_wait true = false.
Proof. reflexivity. Qed.
