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

(* Direct replacement publishes one dense image. Extent coverage and the
   exact logical delta describe that same image. Other inodes' logical
   bytes and reservations are outside the edit. The commit machinery
   supplies the selection result; this model does not prove media I/O. *)
Record file_image := {
  image_bytes : nat;
  data_extent_bytes : nat;
  reserved_extent_bytes : nat;
}.

Definition replace_image (size : nat) :=
  {| image_bytes := size; data_extent_bytes := size;
     reserved_extent_bytes := 0 |}.

Definition replace_delta (before : file_image) (size : nat) : Z * Z :=
  ((Z.of_nat size - Z.of_nat (data_extent_bytes before))%Z,
   (- Z.of_nat (reserved_extent_bytes before))%Z).

Theorem direct_replace_updates_only_old_file_charge before size other_data other_reserved :
  ((other_data + Z.of_nat (data_extent_bytes before) + fst (replace_delta before size))%Z,
   (other_reserved + Z.of_nat (reserved_extent_bytes before) + snd (replace_delta before size))%Z) =
  ((other_data + Z.of_nat (data_extent_bytes (replace_image size)))%Z,
   (other_reserved + Z.of_nat (reserved_extent_bytes (replace_image size)))%Z).
Proof. unfold replace_delta, replace_image; simpl; f_equal; lia. Qed.

Definition select_replacement (before : file_image) (size : nat) (checked selected : bool) :=
  if checked && selected then replace_image size else before.

Theorem direct_replace_refusal_keeps_predecessor before size checked :
  select_replacement before size checked false = before.
Proof. now destruct checked. Qed.

Theorem direct_replace_selection_agrees_with_extent_map before size :
  let after := select_replacement before size true true in
  image_bytes after = data_extent_bytes after /\ reserved_extent_bytes after = 0.
Proof. simpl; auto. Qed.

Print Assumptions no_selection_on_failed_accounting.
Print Assumptions no_future_accounting_on_predecessor.
Print Assumptions selected_accounting_is_exact.
Print Assumptions live_usage_is_stable_across_publication.
Print Assumptions live_usage_releases_only_final_charge.
Print Assumptions direct_replace_updates_only_old_file_charge.
Print Assumptions direct_replace_refusal_keeps_predecessor.
Print Assumptions direct_replace_selection_agrees_with_extent_map.
