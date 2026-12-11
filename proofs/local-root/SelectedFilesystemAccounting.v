From Stdlib Require Import Arith Bool.

Record Counters := ledger { logical : nat; physical : nat; reserved : nat }.

(* Old independent rows carry neither the root identity nor its epoch. *)
Definition separate_rows (row : Counters) (book_logical selected_reserved : nat) :=
  ledger (Nat.max (logical row) book_logical) (physical row) selected_reserved.

Example stale_rows_overcharge_a_selected_shrink :
  separate_rows (ledger 128 128 0) 128 0 <> ledger 0 0 0.
Proof. discriminate. Qed.

(* The authentication check binds the complete ledger to the selected root.
   The Pool reservation comes from that same selector, not a retained root. *)
Definition recover (ledger_at_root : option Counters) (authenticated : bool)
    (pool_reserved : nat) :=
  match ledger_at_root with
  | Some selected =>
      if authenticated && Nat.eqb (reserved selected) pool_reserved
      then Some selected else None
  | None => None
  end.

Theorem authenticated_selection_recovers_exact_ledger :
  forall selected,
    recover (Some selected) true (reserved selected) = Some selected.
Proof. intros. unfold recover. simpl. now rewrite Nat.eqb_refl. Qed.

Theorem missing_or_invalid_required_ledger_refuses :
  forall selected grant,
    recover None true grant = None /\ recover (Some selected) false grant = None.
Proof. intros. split; reflexivity. Qed.

Theorem reservation_disagreement_refuses :
  forall selected grant, reserved selected <> grant ->
    recover (Some selected) true grant = None.
Proof. intros. apply Nat.eqb_neq in H. unfold recover. simpl. now rewrite H. Qed.

Print Assumptions stale_rows_overcharge_a_selected_shrink.
Print Assumptions authenticated_selection_recovers_exact_ledger.
Print Assumptions missing_or_invalid_required_ledger_refuses.
Print Assumptions reservation_disagreement_refuses.
