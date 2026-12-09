(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

Inductive Handoff := Parked | Posted | Unknown | Completed.
Inductive SendResult := NoBytes | PartOfFrame | WholeFrame.

Definition send state result :=
  match state with
  | Parked =>
      match result with
      | NoBytes => Parked
      | PartOfFrame => Unknown
      | WholeFrame => Posted
      end
  | _ => state
  end.

Definition abandon state := match state with Posted => Unknown | _ => state end.
Definition may_retry state := match state with Parked => true | _ => false end.

Theorem no_bytes_preserve_retry : may_retry (send Parked NoBytes) = true.
Proof. reflexivity. Qed.

Theorem partial_transfer_cannot_be_retried result :
  may_retry (send (send Parked PartOfFrame) result) = false.
Proof. reflexivity. Qed.

Theorem a_dropped_post_is_uncertain : abandon (send Parked WholeFrame) = Unknown.
Proof. reflexivity. Qed.

Print Assumptions partial_transfer_cannot_be_retried.
Print Assumptions a_dropped_post_is_uncertain.
