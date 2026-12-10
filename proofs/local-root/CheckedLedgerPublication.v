From Stdlib Require Import Arith Bool.

(* The closure that prepares the authenticated filesystem objects can
   fail before the owner can select their root. *)
Definition select (before : nat) (checked : option nat) (selected : bool) :=
  match checked, selected with
  | Some counters, true => counters
  | _, _ => before
  end.

Theorem no_selection_on_failed_accounting : forall before selected,
  select before None selected = before.
Proof. reflexivity. Qed.

Theorem no_future_accounting_on_predecessor : forall before checked,
  select before checked false = before.
Proof. intros before [counters|]; reflexivity. Qed.

Theorem selected_accounting_is_exact : forall before counters,
  select before (Some counters) true = counters.
Proof. reflexivity. Qed.

Print Assumptions no_selection_on_failed_accounting.
Print Assumptions no_future_accounting_on_predecessor.
Print Assumptions selected_accounting_is_exact.
