(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

Inductive phase := Canonical | Marker | Receipt | Complete | Fenced.
Inductive edge : phase -> phase -> Prop :=
| marker_verified : edge Canonical Marker
| receipt_verified : edge Marker Receipt
| exact_full : edge Receipt Complete
| failed p : edge p Fenced.

Definition may_ack p same_stamp current fresh :=
  match p with Complete => same_stamp && current && fresh | _ => false end.

Theorem no_early_ack p s c f : may_ack p s c f = true -> p = Complete.
Proof. destruct p; cbn; congruence. Qed.

Theorem no_receipt_before_marker p : edge p Receipt -> p = Marker.
Proof. intro H. inversion H. reflexivity. Qed.

Theorem no_complete_before_receipt p : edge p Complete -> p = Receipt.
Proof. intro H. inversion H. reflexivity. Qed.

(* HELD blocks ordinary installs and the follower gate requires WORK.
   Reusing the stamp without WORK leaves the already paid WRITE intact. *)
Definition grants_follower held work := held && work.
Theorem held_suffix_admits_no_new_follower : grants_follower true false = false.
Proof. reflexivity. Qed.

Print Assumptions no_early_ack.
Print Assumptions no_receipt_before_marker.
Print Assumptions no_complete_before_receipt.
Print Assumptions held_suffix_admits_no_new_follower.
