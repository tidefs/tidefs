(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive handoff := InFlight | Stable | Lost.

Record ticket := {
  owner : nat;
  epoch : nat;
  first : nat
}.

Definition matches (a b : ticket) :=
  (owner a =? owner b) && (epoch a =? epoch b) && (first a =? first b).

Definition retire (current verified : ticket) (result : handoff) : option nat :=
  match result with
  | Stable => if matches current verified then Some (first current + 2) else None
  | _ => None
  end.

Theorem no_inflight_or_lost_retirement current verified result next :
  retire current verified result = Some next -> result = Stable.
Proof. destruct result; cbn; try discriminate. auto. Qed.

Theorem retirement_rechecks_exact_frontier current verified result next :
  retire current verified result = Some next ->
  owner current = owner verified /\ epoch current = epoch verified /\
  first current = first verified /\ next = first current + 2.
Proof.
  destruct result; cbn; try discriminate.
  unfold matches.
  destruct (((owner current =? owner verified) && (epoch current =? epoch verified)) &&
            (first current =? first verified)) eqn:E; try discriminate.
  apply andb_true_iff in E as [E Sf].
  apply andb_true_iff in E as [Ow Ep].
  apply Nat.eqb_eq in Ow, Ep, Sf.
  intros H. inversion H. auto.
Qed.
Print Assumptions retirement_rechecks_exact_frontier.
