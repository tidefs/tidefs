(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The provider supplies the recovered selector outcome. This model does
   not derive that outcome from barriers, writes, or torn sector states. *)
Section Mapping.
  Context {Reference : Type}.
  Definition path := nat -> nat -> option Reference.

  Definition replace_slot (old : path) leaf slot (replacement : Reference) : path :=
    fun other_leaf other_slot =>
      if (Nat.eqb leaf other_leaf && Nat.eqb slot other_slot)%bool
      then Some replacement else old other_leaf other_slot.

  Definition selected (successor : bool) (old new : path) : path :=
    if successor then new else old.

  Theorem staging_does_not_change_the_selected_path old leaf slot replacement i j :
    selected false old (replace_slot old leaf slot replacement) i j = old i j.
  Proof. reflexivity. Qed.

  Theorem selected_replacement_changes_exactly_its_slot old leaf slot replacement :
    selected true old (replace_slot old leaf slot replacement) leaf slot = Some replacement.
  Proof. unfold selected, replace_slot. now rewrite !Nat.eqb_refl. Qed.

  Theorem selected_replacement_preserves_other_paths old leaf slot replacement i j :
    (leaf <> i \/ slot <> j) ->
    selected true old (replace_slot old leaf slot replacement) i j = old i j.
  Proof.
    unfold selected, replace_slot.
    intros [OtherLeaf | OtherSlot].
    - apply Nat.eqb_neq in OtherLeaf. now rewrite OtherLeaf.
    - apply Nat.eqb_neq in OtherSlot. now rewrite OtherSlot, andb_false_r.
  Qed.
End Mapping.

(* A preserved raw sequence does not grant permission to use an old
   physical address. Refusal here is distinct from an absent path slot. *)
Definition physical_reference_current saved_offset saved_seq live_offset live_seq :=
  (Nat.eqb saved_offset live_offset && Nat.eqb saved_seq live_seq)%bool.

Theorem preserving_sequence_does_not_authorize_an_old_offset saved live sequence :
  saved <> live -> physical_reference_current saved sequence live sequence = false.
Proof.
  unfold physical_reference_current. intros Moved.
  apply Nat.eqb_neq in Moved. now rewrite Moved.
Qed.

Print Assumptions staging_does_not_change_the_selected_path.
Print Assumptions selected_replacement_changes_exactly_its_slot.
Print Assumptions selected_replacement_preserves_other_paths.
Print Assumptions preserving_sequence_does_not_authorize_an_old_offset.

(* The selected inventory supplies the location. The reference supplies
   both immutable frame births and the expected receipt generation/digest. *)
Record stable_birth := Birth {
  named_key : nat;
  payload_sequence : nat;
  receipt_sequence : nat;
  receipt_generation : nat;
  payload_digest : nat;
}.

Definition stable_birth_eq (a b : stable_birth) : {a = b} + {a <> b}.
Proof. decide equality; apply Nat.eq_dec. Defined.

Definition resolve_current (want : stable_birth) (entry : option (stable_birth * nat)) :=
  match entry with
  | Some (observed, offset) => if stable_birth_eq want observed then Some offset else None
  | None => None
  end.

Theorem same_birth_resolves_at_selected_offset birth offset :
  resolve_current birth (Some (birth, offset)) = Some offset.
Proof. unfold resolve_current. destruct (stable_birth_eq birth birth); congruence. Qed.

Theorem a_new_birth_cannot_serve_an_old_reference wanted indexed offset :
  wanted <> indexed -> resolve_current wanted (Some (indexed, offset)) = None.
Proof. unfold resolve_current. destruct (stable_birth_eq wanted indexed); congruence. Qed.

Print Assumptions same_birth_resolves_at_selected_offset.
Print Assumptions a_new_birth_cannot_serve_an_old_reference.

(* The wrapper may expose the birth after a strict seal under the same
   selected owner. This model does not derive a seal from device writes. *)
Definition funded_birth (same_selection sealed : bool) (wanted offered : nat)
    (birth : stable_birth) :=
  if (same_selection && sealed && Nat.leb wanted offered)%bool
  then Some birth else None.

Theorem unselected_owner_cannot_expose_birth sealed need credit birth :
  funded_birth false sealed need credit birth = None.
Proof. reflexivity. Qed.

Theorem underfunding_cannot_expose_birth need credit birth :
  credit < need -> funded_birth true true need credit birth = None.
Proof. intro Short. unfold funded_birth. simpl. apply Nat.leb_gt in Short. now rewrite Short. Qed.

Theorem funded_seal_exposes_only_its_observed_birth need credit birth :
  need <= credit -> funded_birth true true need credit birth = Some birth.
Proof. intro Fits. unfold funded_birth. simpl. apply Nat.leb_le in Fits. now rewrite Fits. Qed.
