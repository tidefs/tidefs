(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lia.

Inductive witness := Current | Pending | Changed | IntegrityFailure.
Inductive delivery := Return | Retain | Replan | Fail.
Definition deliver map payload :=
  match map, payload with
  | IntegrityFailure, _ | _, IntegrityFailure => Fail
  | Changed, _ | _, Changed => Replan
  | Pending, _ | _, Pending => Retain
  | Current, Current => Return
  end.

Theorem pending_final_witness_keeps_paid_bytes :
  deliver Current Pending = Retain /\ deliver Pending Current = Retain.
Proof. split; reflexivity. Qed.

Theorem changed_integrity_never_replans other :
  deliver IntegrityFailure other = Fail.
Proof. destruct other; reflexivity. Qed.

Definition may_prepare now deadline private parked :=
  Nat.ltb now deadline && (private || negb parked).

Theorem ordinary_rejoin_cannot_extend_the_original_deadline
  (now later deadline : nat) private parked :
  deadline <= now -> now <= later -> may_prepare later deadline private parked = false.
Proof.
  intros H H'. unfold may_prepare.
  assert (E : Nat.ltb later deadline = false) by (apply Nat.ltb_ge; lia).
  now rewrite E.
Qed.

Print Assumptions pending_final_witness_keeps_paid_bytes.
Print Assumptions changed_integrity_never_replans.
Print Assumptions ordinary_rejoin_cannot_extend_the_original_deadline.
