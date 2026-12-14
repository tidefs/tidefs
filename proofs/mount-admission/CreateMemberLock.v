(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

From Coq Require Import List.
Import ListNotations.
(* The OS observes acquisition, contention or another lock error. Neither
   refusal carries the identity of the holder. A format write is only
   permitted after the first pass has acquired the entire member roster. *)
Inductive lock_result := Acquired | WouldBlock | LockError.
Inductive decision := FormatAllowed | Busy | LockFailed.

Fixpoint admit (members : list lock_result) : decision :=
  match members with
  | nil => FormatAllowed
  | Acquired :: rest => admit rest
  | WouldBlock :: _ => Busy
  | LockError :: _ => LockFailed
  end.

Definition may_write (members : list lock_result) : bool :=
  match admit members with FormatAllowed => true | _ => false end.

Theorem first_unacquired_member_refuses rest :
  admit (WouldBlock :: rest) = Busy /\
  admit (LockError :: rest) = LockFailed.
Proof. simpl; auto. Qed.

Theorem acquired_members_do_not_authorize_an_incomplete_roster n rest :
  admit rest <> FormatAllowed ->
  may_write (List.repeat Acquired n ++ rest) = false.
Proof.
  unfold may_write. induction n; simpl.
  - destruct (admit rest); congruence.
  - exact IHn.
Qed.

Print Assumptions first_unacquired_member_refuses.
Print Assumptions acquired_members_do_not_authorize_an_incomplete_roster.

Definition reports_create_not_started (members : list lock_result) : bool :=
  match admit members with FormatAllowed => false | _ => true end.

Theorem member_lock_refusal_truthfully_reports_not_started members :
  reports_create_not_started members = true -> may_write members = false.
Proof. unfold reports_create_not_started, may_write. destruct (admit members); congruence. Qed.

Print Assumptions member_lock_refusal_truthfully_reports_not_started.
