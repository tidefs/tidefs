(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* One serial FUSE receiver publishes demand around the callback. A
   scheduler sample controls only admission of the next service tick; a
   tick admitted before demand may still complete. This is not a model
   of queued kernel requests or work detached by a callback. *)
Inductive dispatch := Receiving | InCallback.
Definition demand d := match d with Receiving => false | InCallback => true end.
Definition admits_tick d ready := andb (negb (demand d)) ready.

Theorem callback_demand_defers_next_tick ready :
  admits_tick InCallback ready = false.
Proof. reflexivity. Qed.

Theorem callback_return_restores_idle_admission ready :
  admits_tick Receiving ready = ready.
Proof. reflexivity. Qed.

Print Assumptions callback_demand_defers_next_tick.
Print Assumptions callback_return_restores_idle_admission.
