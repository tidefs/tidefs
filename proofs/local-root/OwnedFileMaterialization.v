(* Retaining a buffer while a dependency is pending does not retire its charge. *)
From Stdlib Require Import Arith Bool.

Inductive Phase := Dirty | Waiting | Materialized | Fenced.
Inductive Completion := Pending | Verified | Invalid.

Definition finish (owner caller held live : nat) (completion : Completion) : Phase :=
  if Nat.eqb owner caller then
    if Nat.eqb held live then
      match completion with
      | Pending => Waiting
      | Verified => Materialized
      | Invalid => Fenced
      end
    else Fenced
  else Waiting.

Definition charged (phase : Phase) : bool :=
  match phase with Materialized => false | _ => true end.

Theorem no_retirement_before_exact_verification : forall owner caller held live completion,
  charged (finish owner caller held live completion) = false ->
  owner = caller /\ held = live /\ completion = Verified.
Proof.
  intros owner caller held live completion H. unfold finish in H.
  destruct (Nat.eqb owner caller) eqn:O; [apply Nat.eqb_eq in O | discriminate].
  destruct (Nat.eqb held live) eqn:V; [apply Nat.eqb_eq in V | discriminate].
  destruct completion; simpl in H; try discriminate; auto.
Qed.

Theorem failed_or_waiting_holds_charge : forall owner caller held live completion,
  completion <> Verified -> charged (finish owner caller held live completion) = true.
Proof.
  intros owner caller held live completion H. unfold finish.
  destruct (Nat.eqb owner caller), (Nat.eqb held live); try reflexivity.
  destruct completion; [reflexivity | contradiction | reflexivity].
Qed.
