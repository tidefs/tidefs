(* A worker carries bytes, not the authority to return a placement. *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

Inductive Phase := Pending | Complete (placements : list nat) | Fenced.
Inductive Check := NotReady | Failed | Verified.
Definition collect (owner caller : nat) (check : Check) (ordered : list nat) : Phase :=
  if Nat.eqb owner caller then
    match check with
    | NotReady => Pending
    | Failed => Fenced
    | Verified => Complete ordered
    end
  else Pending.

Theorem other_owner_cannot_consume : forall owner caller check ordered,
  owner <> caller -> collect owner caller check ordered = Pending.
Proof. intros. unfold collect. apply Nat.eqb_neq in H; now rewrite H. Qed.

Theorem placement_requires_exact_owner_and_verification : forall owner caller check ordered receipts,
  collect owner caller check ordered = Complete receipts ->
  owner = caller /\ check = Verified /\ receipts = ordered.
Proof.
  intros owner caller check ordered receipts H. unfold collect in H.
  destruct (Nat.eqb owner caller) eqn:E; [apply Nat.eqb_eq in E | discriminate].
  destruct check; inversion H; auto.
Qed.
