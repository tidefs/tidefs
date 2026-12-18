From Stdlib Require Import Arith.PeanoNat Bool.Bool Lia.

(* Cursors are byte offsets in the separate framing stream. A write transfers
   bytes only in its submitted range. No durability or atomic-sector claim
   follows from this transfer model. *)
Definition page_size : nat := 4096.

Section Framing.
Variable byte : Type.
Definition image := nat -> byte.

Definition written_prefix (base transferred : nat) (before new_bytes : image) : image :=
  fun pos => if (base <=? pos) && (pos <? base + transferred)
            then new_bytes (pos - base) else before pos.

Inductive choice := predecessor | successor.

Definition select (requested transferred : nat) (prepared first_normal : bool) : choice :=
  if (requested =? transferred) && prepared && first_normal
  then successor else predecessor.

Theorem short_batch_keeps_selected_pages :
  forall boundary pages transferred before src prepared first_normal,
    transferred < pages * page_size ->
    select (pages * page_size) transferred prepared first_normal = predecessor /\
    forall pos, pos < boundary * page_size ->
      written_prefix (boundary * page_size) transferred before src pos = before pos.
Proof.
  intros * Hshort. split.
  - unfold select. destruct (Nat.eqb_spec (pages * page_size) transferred); [lia|reflexivity].
  - intros pos Hbefore. unfold written_prefix.
    destruct (Nat.leb_spec (boundary * page_size) pos); [lia|reflexivity].
Qed.

Theorem selected_successor_requires_complete_transfer_and_both_gates :
  forall requested transferred prepared first_normal,
    select requested transferred prepared first_normal = successor ->
    requested = transferred /\ prepared = true /\ first_normal = true.
Proof.
  intros * H. unfold select in H.
  destruct (Nat.eqb_spec requested transferred), prepared, first_normal;
    try discriminate; auto.
Qed.
End Framing.

Print Assumptions short_batch_keeps_selected_pages.
Print Assumptions selected_successor_requires_complete_transfer_and_both_gates.
