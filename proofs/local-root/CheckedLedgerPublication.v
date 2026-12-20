From Stdlib Require Import Arith Bool List ZArith Lia.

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

(* Final inode removal releases extent charges, not just the readable prefix.
   KEEP_SIZE reservations may begin beyond EOF and still consume capacity. *)
Record final_inode_charge := {
  final_data_bytes : nat;
  final_reserved_before_eof : nat;
  final_reserved_past_eof : nat;
}.

Definition final_extent_charge inode :=
  final_data_bytes inode + final_reserved_before_eof inode +
    final_reserved_past_eof inode.

Definition eof_clipped_charge inode :=
  final_data_bytes inode + final_reserved_before_eof inode.

Definition usage_after_inode_removal other inode (linked held : bool) :=
  if linked || held then other + final_extent_charge inode else other.

Theorem final_removal_releases_data_and_reservations_past_eof other inode :
  usage_after_inode_removal other inode false false = other /\
  other + final_extent_charge inode - usage_after_inode_removal other inode false false =
    eof_clipped_charge inode + final_reserved_past_eof inode.
Proof. unfold usage_after_inode_removal, final_extent_charge, eof_clipped_charge; simpl; lia. Qed.

Theorem linked_or_held_inode_preserves_charge other inode linked held :
  linked || held = true ->
  usage_after_inode_removal other inode linked held = other + final_extent_charge inode.
Proof. unfold usage_after_inode_removal; now intros ->. Qed.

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

(* A content identity may retain its cached allocation rows when a Pool
   placement receipt changes independently. Direct replacement uses those
   rows for capacity estimates, not as evidence to supersede the image.
   Both cache paths authenticate the selected non-hole chunks; the Rust
   readers supply each validation (receipt, checksum, and decode). *)
Definition direct_replacement_checks (warm : bool) (cold warm_checks : list bool) :=
  forallb (fun valid => valid) (if warm then warm_checks else cold).

Theorem direct_replacement_cache_transparency warm checks :
  direct_replacement_checks warm checks checks = direct_replacement_checks false checks checks.
Proof. now destruct warm. Qed.

Theorem direct_replacement_keeps_invalid_predecessor warm pre post before size selected :
  select_replacement before size
    (direct_replacement_checks warm (pre ++ false :: post) (pre ++ false :: post))
    selected = before.
Proof.
  rewrite direct_replacement_cache_transparency.
  unfold direct_replacement_checks. rewrite forallb_app.
  destruct (forallb (fun valid => valid) pre); reflexivity.
Qed.

Print Assumptions no_selection_on_failed_accounting.
Print Assumptions no_future_accounting_on_predecessor.
Print Assumptions selected_accounting_is_exact.
Print Assumptions live_usage_is_stable_across_publication.
Print Assumptions live_usage_releases_only_final_charge.
Print Assumptions final_removal_releases_data_and_reservations_past_eof.
Print Assumptions linked_or_held_inode_preserves_charge.
Print Assumptions direct_replace_updates_only_old_file_charge.
Print Assumptions direct_replace_refusal_keeps_predecessor.
Print Assumptions direct_replace_selection_agrees_with_extent_map.
Print Assumptions direct_replacement_cache_transparency.
Print Assumptions direct_replacement_keeps_invalid_predecessor.
