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
