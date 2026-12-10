From Stdlib Require Import Arith Bool.

Inductive Boundary := Materialized | Selected | Retired.
Definition root_at (before after : nat) (at_boundary : Boundary) :=
  match at_boundary with Materialized => before | _ => after end.
Definition log_at (at_boundary : Boundary) :=
  match at_boundary with Retired => false | _ => true end.
Definition needs_replay (selected target : nat) (pending : bool) :=
  pending && (selected <? target).

Theorem prepare_does_not_cover_intent : forall before target,
  before < target ->
  needs_replay (root_at before target Materialized) target (log_at Materialized) = true.
Proof. intros. apply Nat.ltb_lt. assumption. Qed.

Theorem selected_covers_intent_without_retiring_it : forall before target,
  log_at Selected = true /\
  needs_replay (root_at before target Selected) target (log_at Selected) = false.
Proof. intros. split; simpl; auto using Nat.ltb_irrefl. Qed.

Theorem retirement_does_not_change_selection : forall before target,
  root_at before target Retired = root_at before target Selected.
Proof. reflexivity. Qed.

Print Assumptions prepare_does_not_cover_intent.
Print Assumptions selected_covers_intent_without_retiring_it.
Print Assumptions retirement_does_not_change_selection.
