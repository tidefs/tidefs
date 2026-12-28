(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool.

Inductive input_route := Rejected | BorrowedWhole | SealedWhole.
Definition choose_input (borrowed_ok fits_image : bool) :=
  if borrowed_ok then (if fits_image then SealedWhole else BorrowedWhole) else Rejected.
Definition posts r := match r with SealedWhole => 1 | _ => 0 end.
Definition may_edit r verified :=
  match r with Rejected => false | BorrowedWhole => true | SealedWhole => verified end.

Theorem no_throwaway_post_for_large_input :
  posts (choose_input true false) = 0.
Proof. reflexivity. Qed.

Theorem posted_input_failure_never_admits_an_edit :
  may_edit (choose_input true true) false = false.
Proof. reflexivity. Qed.

Inductive read_result := NotPosted | Failed | VerifiedBoth.
Definition may_join result exact_owner before_deadline :=
  match result with VerifiedBoth => exact_owner && before_deadline | _ => false end.

Theorem failed_or_late_mirror_read_cannot_join exact_owner :
  may_join Failed exact_owner true = false /\ may_join VerifiedBoth exact_owner false = false.
Proof. destruct exact_owner; split; reflexivity. Qed.

Print Assumptions no_throwaway_post_for_large_input.
Print Assumptions posted_input_failure_never_admits_an_edit.
Print Assumptions failed_or_late_mirror_read_cannot_join.
