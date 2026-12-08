(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool PeanoNat.

(* Exact request identifies principal, grant, operation, names and expected
   predecessor. Neither a client-proposed successor nor a local observation
   without a fresh majority may enter the response path. *)
Inductive reply := Denied | Conflict | Prior (root : nat) | Propose (root : nat).
Definition decide majority authentic open current expected request saved verified_plan :=
  if majority && authentic then
    match saved with
    | Some (original, root) => if original =? request then Prior root else Conflict
    | None => if open && (expected =? current) then
        match verified_plan with Some root => Propose root | None => Denied end
      else Denied
    end
  else Denied.

Theorem no_holder_result_without_majority authentic open current expected request saved plan :
  decide false authentic open current expected request saved plan = Denied.
Proof. reflexivity. Qed.

Theorem holder_successor_comes_from_verified_plan majority authentic open current expected request saved plan root :
  decide majority authentic open current expected request saved plan = Propose root ->
  majority = true /\ authentic = true /\ saved = None /\ open = true /\ expected = current /\ plan = Some root.
Proof.
  unfold decide. destruct (majority && authentic) eqn:G; [|discriminate].
  apply andb_true_iff in G as [M A]. destruct saved as [[original before]|].
  - destruct (original =? request); discriminate.
  - destruct (open && (expected =? current)) eqn:P; [|discriminate].
    apply andb_true_iff in P as [O E]. apply Nat.eqb_eq in E.
    destruct plan as [p|]; [|discriminate]. intros H; inversion H. repeat split; assumption || reflexivity.
Qed.

Theorem historical_rename_binds_exact_request majority authentic open current expected request saved plan root :
  decide majority authentic open current expected request saved plan = Prior root ->
  majority = true /\ authentic = true /\ saved = Some (request, root).
Proof.
  unfold decide. destruct (majority && authentic) eqn:G; [|discriminate].
  apply andb_true_iff in G as [M A]. destruct saved as [[original before]|].
  - destruct (original =? request) eqn:E; [|discriminate].
    apply Nat.eqb_eq in E. intros H; inversion H. repeat split; assumption || now subst.
  - destruct (open && (expected =? current)); [destruct plan|]; discriminate.
Qed.
