From Stdlib Require Import Arith Bool ZArith Lia.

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

(* Live usage is the mounted dataset's accepted charge, not the last
   selected root or the physical append reservation. Model the total
   logical data, unwritten reservations and retained-orphan charge after
   the ledger has bounded decrements for each counter. *)
Definition live_usage (committed pending : Z) := (committed + pending)%Z.

Theorem live_usage_is_stable_across_publication : forall committed pending,
  live_usage committed pending = live_usage (committed + pending) 0.
Proof. unfold live_usage; lia. Qed.

Theorem live_usage_releases_only_final_charge : forall committed pending removed,
  (0 <= removed <= live_usage committed pending)%Z ->
  live_usage committed (pending - removed) = (live_usage committed pending - removed)%Z.
Proof. unfold live_usage; lia. Qed.

Print Assumptions no_selection_on_failed_accounting.
Print Assumptions no_future_accounting_on_predecessor.
Print Assumptions selected_accounting_is_exact.
Print Assumptions live_usage_is_stable_across_publication.
Print Assumptions live_usage_releases_only_final_charge.
