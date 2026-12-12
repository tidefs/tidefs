(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* Each occupied slot holds a completion and its generation pin. A reply
   timeout does not clear occupancy: only terminal custody can clear it. *)
Definition full (first second : bool) := first && second.
Definition may_admit first second := negb (full first second).
Definition retire occupied terminal := occupied && negb terminal.
Definition ready (kernel_ready write_ready first_ready second_ready : bool) :=
  kernel_ready || write_ready || first_ready || second_ready.

Theorem no_third_admission : may_admit true true = false.
Proof. reflexivity. Qed.

Theorem second_ready_wakes_without_first : ready false false false true = true.
Proof. reflexivity. Qed.

Theorem settling_second_does_not_release_first :
  (retire true false, retire true true) = (true, false).
Proof. reflexivity. Qed.

Theorem two_abandoned_requests_still_exhaust_slots :
  may_admit (retire true false) (retire true false) = false.
Proof. reflexivity. Qed.

Print Assumptions no_third_admission.
Print Assumptions second_ready_wakes_without_first.
Print Assumptions settling_second_does_not_release_first.
Print Assumptions two_abandoned_requests_still_exhaust_slots.
