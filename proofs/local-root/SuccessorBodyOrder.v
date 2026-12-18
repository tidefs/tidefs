(* Preparation has no access to the member; only the head can open admission. *)
From Stdlib Require Import Bool.

Inductive Head := Held | Committed | Failed.
Inductive Body := Lent | Checked | Invalid | Cancelled.
Inductive Request := Waiting | Acknowledged | Refused.

Definition may_join head body matching :=
  match head, body with
  | Committed, Checked => matching
  | _, _ => false
  end.

Definition settle head body matching :=
  match head, body with
  | Failed, _ | _, Cancelled => Refused
  | Held, _ | Committed, Lent => Waiting
  | Committed, _ => if may_join head body matching then Acknowledged else Refused
  end.

Theorem no_ack_from_preparation_alone : forall head body matching,
  settle head body matching = Acknowledged ->
  head = Committed /\ body = Checked /\ matching = true.
Proof. destruct head, body, matching; simpl; intro H; try discriminate; auto. Qed.

Theorem failed_head_never_allows_the_successor_to_join : forall body matching,
  may_join Failed body matching = false /\ settle Failed body matching = Refused.
Proof. destruct body; simpl; auto. Qed.
