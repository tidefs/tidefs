(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

Section Read.
Context {Byte : Type}.
Variable zero : Byte.

(* Body bytes and exact identity have already been checked at admission.
   Revalidation is a trusted equality check here, not a model of its digest. *)
Definition serve (selected : option (list Byte)) (checked : option (list Byte))
    (offset count : nat) : option (list Byte) :=
  match selected, checked with
  | None, _ => Some (repeat zero count)
  | Some admitted, Some data => Some (firstn count (skipn offset data))
  | Some _, None => None
  end.

Lemma resident_and_checked_read_agree data offset count :
  serve (Some data) (Some data) offset count =
  Some (firstn count (skipn offset data)).
Proof. reflexivity. Qed.

Lemma damaged_extent_is_not_a_hole data at_byte count :
  serve (Some data) None at_byte count = None.
Proof. reflexivity. Qed.

Lemma hole_needs_no_io offset count :
  serve None None offset count = Some (repeat zero count).
Proof. reflexivity. Qed.

Lemma selected_slice_fits data offset count :
  offset + count <= length data ->
  option_map (@length Byte) (serve (Some data) (Some data) offset count) = Some count.
Proof. simpl. rewrite length_firstn, length_skipn. intros H. f_equal. apply Nat.min_l. lia. Qed.
End Read.

Print Assumptions resident_and_checked_read_agree.
Print Assumptions damaged_extent_is_not_a_hole.
Print Assumptions hole_needs_no_io.
Print Assumptions selected_slice_fits.
