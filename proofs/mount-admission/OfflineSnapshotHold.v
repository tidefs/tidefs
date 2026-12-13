(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool.

Inductive adjustment := TakeHold | ReleaseHold.
Inductive target := Bookmark | SnapshotOrClone (holds : nat).
Definition next_count limit edit row :=
  match row with
  | Some (SnapshotOrClone holds) =>
      match edit with
      | TakeHold => if holds <? limit then Some (S holds) else None
      | ReleaseHold => match holds with 0 => None | S n => Some n end
      end
  | _ => None
  end.

(* The same check runs on the authenticated root under the import claim
   before writable open and again on the root recovered by the writer. *)
Definition writer_admitted limit claim authenticated edit row :=
  if claim && authenticated then next_count limit edit row else None.

Theorem no_writer_for_missing_or_bookmarked_target limit claim authenticated edit :
  writer_admitted limit claim authenticated edit None = None /\
  writer_admitted limit claim authenticated edit (Some Bookmark) = None.
Proof. destruct claim, authenticated; split; reflexivity. Qed.

Theorem no_writer_for_unheld_release limit claim authenticated :
  writer_admitted limit claim authenticated ReleaseHold (Some (SnapshotOrClone 0)) = None.
Proof. destruct claim, authenticated; reflexivity. Qed.

Theorem accepted_hold_requires_authority_and_room limit claim authenticated holds count :
  writer_admitted limit claim authenticated TakeHold (Some (SnapshotOrClone holds)) = Some count ->
  claim = true /\ authenticated = true /\ holds < limit /\ count = S holds.
Proof.
  destruct claim, authenticated; cbn [writer_admitted andb next_count]; try discriminate.
  destruct (holds <? limit) eqn:E; try discriminate.
  apply Nat.ltb_lt in E. intros H. injection H as H. auto.
Qed.

Print Assumptions no_writer_for_missing_or_bookmarked_target.
Print Assumptions no_writer_for_unheld_release.
Print Assumptions accepted_hold_requires_authority_and_room.
