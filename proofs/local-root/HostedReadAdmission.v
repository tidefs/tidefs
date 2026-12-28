(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia.

Inductive read_exit := Unposted | Stale | Unsupported | Failed | Verified.
Inductive next_turn := Rebind | Guarded | Stop | Deliver.

Definition decide (budget : nat) (exit : read_exit) : next_turn :=
  match budget, exit with
  | S _, Unposted | S _, Stale => Rebind
  | S _, Unsupported => Guarded
  | S _, Verified => Deliver
  | _, _ => Stop
  end.

Theorem no_terminal_retry budget : decide budget Failed = Stop.
Proof. destruct budget; reflexivity. Qed.

Theorem only_positive_compatibility budget exit :
  decide budget exit = Guarded -> exit = Unsupported.
Proof. destruct budget, exit; simpl; congruence. Qed.

Theorem only_verified_delivery budget exit :
  decide budget exit = Deliver -> exit = Verified.
Proof. destruct budget, exit; simpl; congruence. Qed.

Theorem rebind_consumes_budget budget exit :
  decide budget exit = Rebind -> Nat.pred budget < budget.
Proof. destruct budget; simpl; [discriminate | lia]. Qed.

Module CheckedPair.
From Stdlib Require Import Bool.
Record record_check := {
  frame : bool; receipt : bool; selected : bool; placement : bool;
  mirrored : bool; both_frames : bool; same_wire : bool; same_body : bool
}.
Definition checked r :=
  frame r && receipt r && selected r && placement r &&
  (negb (mirrored r) || (both_frames r && same_wire r && same_body r)).
Definition release r complete fresh := checked r && complete && fresh.
Theorem mirror r c f : mirrored r = true -> release r c f = true ->
  both_frames r = true /\ same_wire r = true /\ same_body r = true.
Proof.
  unfold release, checked. intros M. rewrite M. simpl.
  repeat rewrite andb_true_iff. tauto.
Qed.
Theorem partial r f : release r false f = false.
Proof. unfold release. now rewrite andb_false_r. Qed.
Theorem stale r c : release r c false = false.
Proof. unfold release. now rewrite andb_false_r. Qed.
Print Assumptions mirror.
Print Assumptions partial.
Print Assumptions stale.
End CheckedPair.
