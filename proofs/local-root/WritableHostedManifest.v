From Stdlib Require Import Arith Bool Lia List.
Import ListNotations.

Record span := { first : nat; width : nat }.
Definition precedes (cut : nat) (r : span) := first r + width r <= cut.

Theorem committed_spans_do_not_touch_append : forall cut r byte,
  precedes cut r -> first r <= byte < first r + width r -> byte < cut.
Proof. unfold precedes. intros. lia. Qed.

Definition permission (same_roster same_inode same_index verified : bool) :=
  same_roster && same_inode && same_index && verified.

Theorem hosted_layout_requires_current_slots_and_inode : forall roster inode index valid,
  permission roster inode index valid = true -> roster = true /\ inode = true /\ index = true /\ valid = true.
Proof. intros [] [] [] []; simpl; intuition discriminate. Qed.

Definition verified_layout (f : nat -> bool) := f 0 && f 1 && f 2.
Theorem bad_parity_refuses_layout : forall f,
  f 2 = false -> verified_layout f = false.
Proof. unfold verified_layout. intros. now rewrite H, andb_false_r. Qed.

Print Assumptions committed_spans_do_not_touch_append.
Print Assumptions hosted_layout_requires_current_slots_and_inode.
Print Assumptions bad_parity_refuses_layout.

Inductive layout_result := retry_current | refuse_damage | select_chunks.
Definition complete_layout (same_inode same_index verified : bool) : layout_result :=
  if same_inode && same_index then
    if verified then select_chunks else refuse_damage
  else retry_current.

Theorem obsolete_layout_error_cannot_determine_reply : forall index verified,
  complete_layout false index verified = retry_current.
Proof. reflexivity. Qed.

Theorem current_layout_still_refuses_damage :
  complete_layout true true false = refuse_damage.
Proof. reflexivity. Qed.

Print Assumptions obsolete_layout_error_cannot_determine_reply.
Print Assumptions current_layout_still_refuses_damage.
