(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool Arith Lia.

(* The selected checkpoint remains an existing Store authority. This model
   does not verify its reachability, selector writes or physical allocation. *)
Inductive First := Admitted | NoCapacity | OtherError.
Inductive Turn := NoSelection | Selected | Uncertain.
Inductive Result := Accepted | Refused | Failed | Fenced.

Definition may_turn singleton quiet unclaimed no_file_grant :=
  singleton && quiet && unclaimed && no_file_grant.

Definition writes_after_turn first allowed turn :=
  match first, allowed, turn with
  | NoCapacity, true, Selected => 2
  | _, _, _ => 1
  end.

Definition finish (first : First) (allowed : bool) (turn : Turn) (fresh : bool) :=
  match first, allowed, turn with
  | Admitted, _, _ => Accepted
  | OtherError, _, _ => Failed
  | NoCapacity, true, Uncertain => Fenced
  | NoCapacity, true, Selected => if fresh then Accepted else Refused
  | NoCapacity, _, _ => Refused
  end.

Theorem one_retry_at_most first allowed turn : writes_after_turn first allowed turn <= 2.
Proof. destruct first, allowed, turn; cbn; lia. Qed.

Theorem retry_requires_clean_singleton_without_claims_or_grants first s q c g turn :
  writes_after_turn first (may_turn s q c g) turn = 2 ->
  first = NoCapacity /\ s = true /\ q = true /\ c = true /\ g = true /\ turn = Selected.
Proof. destruct first, s, q, c, g, turn; cbn; intros H; try discriminate; repeat split; reflexivity. Qed.

Theorem accepted_retry_requires_fresh_capacity allowed turn fresh :
  finish NoCapacity allowed turn fresh = Accepted ->
  allowed = true /\ turn = Selected /\ fresh = true.
Proof. destruct allowed, turn, fresh; cbn; intros H; try discriminate; repeat split; reflexivity. Qed.

Theorem no_retry_after_uncertainty fresh :
  finish NoCapacity true Uncertain fresh = Fenced /\
  writes_after_turn NoCapacity true Uncertain = 1.
Proof. split; reflexivity. Qed.

Theorem successful_ordinary_write_does_not_run_pressure_retry allowed turn fresh :
  finish Admitted allowed turn fresh = Accepted /\ writes_after_turn Admitted allowed turn = 1.
Proof. split; reflexivity. Qed.

Print Assumptions one_retry_at_most.
Print Assumptions retry_requires_clean_singleton_without_claims_or_grants.
Print Assumptions accepted_retry_requires_fresh_capacity.
Print Assumptions no_retry_after_uncertainty.
Print Assumptions successful_ordinary_write_does_not_run_pressure_retry.
