From Stdlib Require Import Arith Bool.

Record Counters := ledger { logical : nat; physical : nat; reserved : nat }.

(* Old independent rows carry neither the root identity nor its epoch. *)
Definition separate_rows (row : Counters) (book_logical selected_reserved : nat) :=
  ledger (Nat.max (logical row) book_logical) (physical row) selected_reserved.

Example stale_rows_overcharge_a_selected_shrink :
  separate_rows (ledger 128 128 0) 128 0 <> ledger 0 0 0.
Proof. discriminate. Qed.

(* Verification represents a checked binding to exactly the selected root.
   A new root that requires a ledger must not fall back to old rows. *)
Definition recover (required : bool) (selected : Counters) (evidence_ok : bool)
    (independent_row : Counters) (book_logical : nat) :=
  if required then (if evidence_ok then Some selected else None)
  else Some (separate_rows independent_row book_logical (reserved selected)).

Theorem authenticated_selection_ignores_stale_rows :
  forall selected row book, recover true selected true row book = Some selected.
Proof. reflexivity. Qed.

Theorem missing_or_invalid_required_ledger_refuses :
  forall selected row book, recover true selected false row book = None.
Proof. reflexivity. Qed.

Print Assumptions stale_rows_overcharge_a_selected_shrink.
Print Assumptions authenticated_selection_ignores_stale_rows.
Print Assumptions missing_or_invalid_required_ledger_refuses.
