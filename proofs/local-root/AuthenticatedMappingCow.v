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
